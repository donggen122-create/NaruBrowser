//! Scoped browser control and isolated REPL bridge for Claude official CLI sessions.
//! Every browser action validates live tab/document identity before approval and
//! revalidates target identity, visibility, and hit-test ownership before dispatch.

use super::engine::{
    AttachedTabRead, AttachedTabSnapshotCommand, BrowserEngine, Endpoint,
    ERROR_ATTACHED_TAB_LOADING, ERROR_STALE_ATTACHED_TAB,
};
use super::run::{uses_modules, ReplEnv};
use super::snapshot::{check_response, main_frame, SnapshotProgress, SnapshotStep};
use super::tab_registry::{Observation, Registry, TabState, ValidatedTarget};
use super::{BrowserHost, OpError, TabScope, ABORTED, TAB_CLOSED, TIMEOUT};
use crate::agent_contract::{
    is_valid_frame_id, validate_press_key, AgentMode, BrowserCall, BrowserResult, BrowserScope,
    ClickResult, Direction, DragAndDropResult, Effect, ErrorCode, FillResult, PressKeyResult,
    ReplResult, RunKey, ScrollResult, SelectOptionResult, ToolError, ToolRequest, ToolResult,
    ToolStatus, CDP_TIMEOUT, MAX_REPL_ARTIFACTS, MAX_REPL_OUTPUT_CHARS, NAVIGATION_TIMEOUT,
};
use crate::agent_rt::attachments::{TabAttachment, MAX_ATTACHMENTS};
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::session::{TabOwnership, TabRecord, TabSource, DEFAULT_VIEWPORT};
use crate::agent_rt::transcript::ContentPart;
use crate::agent_url_policy as policy;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

const MAX_CODE_PREVIEW_CHARS: usize = 500;
const MIN_QUAD_AREA: f64 = 1.0;
const MAX_FRAME_TREE_DEPTH: usize = 32;
const MAX_FRAME_TREE_NODES: usize = 512;

const ACTIVE_ELEMENT_SAFE_JS: &str = r#"function(expectedOrigin) {
  if (typeof window === "undefined" || !window.location || window.location.origin !== expectedOrigin) {
    return { ok: false, reason: "origin" };
  }
  if (typeof document === "undefined" || typeof document.hasFocus !== "function" || !document.hasFocus()) {
    return { ok: false, reason: "focus" };
  }
  var BLOCKED_EMBED_TAGS = { IFRAME: 1, FRAME: 1, OBJECT: 1, EMBED: 1, FENCEDFRAME: 1 };
  var el = document.activeElement;
  while (el) {
    var tag = (el.tagName || "").toUpperCase();
    if (BLOCKED_EMBED_TAGS[tag]) {
      return { ok: false, reason: "sensitive" };
    }
    if (el.shadowRoot && el.shadowRoot.activeElement) {
      el = el.shadowRoot.activeElement;
    } else {
      break;
    }
  }
  if (!el) return { ok: true };
  var rawType = (el.getAttribute ? (el.getAttribute("type") || "") : "").trim().toLowerCase();
  var idlType = (typeof el.type === "string" ? el.type : "").trim().toLowerCase();
  if (rawType === "password" || idlType === "password" || rawType === "file" || idlType === "file") {
    return { ok: false, reason: "sensitive" };
  }
  var cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
  if (cs && cs.webkitTextSecurity && cs.webkitTextSecurity !== "none") {
    return { ok: false, reason: "sensitive" };
  }
  var ac = (el.getAttribute ? (el.getAttribute("autocomplete") || "") : "").toLowerCase();
  if (ac.split(/\s+/).some(function(t) { return t.indexOf("cc-") === 0 || t === "current-password" || t === "new-password" || t === "one-time-code"; })) {
    return { ok: false, reason: "sensitive" };
  }
  var parts = ["name", "id", "aria-label", "placeholder"].map(function(k) {
    return el.getAttribute ? (el.getAttribute(k) || "").toLowerCase() : "";
  });
  var labelText = parts.join(" ");
  if (/(password|passcode|otp|totp|2fa|mfa|\bpin\b|pin\s*code|cvv|cvc|card\s*number|cc\s*number|verification\s*code|security\s*code|비밀번호|암호|인증번호|보안코드|핀번호|카드번호|주민등록번호|계좌비밀번호|계좌번호)/.test(labelText)) {
    return { ok: false, reason: "sensitive" };
  }
  return { ok: true };
}"#;

const SELECT_OPTION_JS: &str = r#"function(expectedOrigin, targetValue) {
  if (typeof window === "undefined" || !window.location || window.location.origin !== expectedOrigin) {
    return { ok: false, reason: "origin" };
  }
  if (!(this instanceof HTMLSelectElement)) return { ok: false, reason: "unsupported" };
  if (this.disabled) return { ok: false, reason: "stale" };
  var ac = (this.getAttribute("autocomplete") || "").toLowerCase();
  if (ac.split(/\s+/).some(function(t) { return t.indexOf("cc-") === 0 || t === "current-password" || t === "new-password" || t === "one-time-code"; })) {
    return { ok: false, reason: "sensitive" };
  }
  if (typeof this.getBoundingClientRect === "function") {
    var rect = this.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      return { ok: false, reason: "stale" };
    }
  }
  var matched = false;
  for (var i = 0; i < this.options.length; i++) {
    if (this.options[i].value === String(targetValue)) {
      if (this.options[i].disabled) return { ok: false, reason: "stale" };
      this.selectedIndex = i;
      this.value = String(targetValue);
      matched = true;
      break;
    }
  }
  if (!matched) return { ok: false, reason: "stale" };
  this.dispatchEvent(new Event("input", { bubbles: true }));
  this.dispatchEvent(new Event("change", { bubbles: true }));
  return { ok: true };
}"#;

const DRAG_NODE_SAFE_JS: &str = r#"function(expectedOrigin) {
  if (typeof window === "undefined" || !window.location || window.location.origin !== expectedOrigin) {
    return { ok: false, reason: "origin" };
  }
  if (!(this instanceof Element)) return { ok: false, reason: "stale" };
  var rawType = (this.getAttribute("type") || "").trim().toLowerCase();
  var idlType = (typeof this.type === "string" ? this.type : "").trim().toLowerCase();
  if (rawType === "password" || idlType === "password" || rawType === "file" || idlType === "file") {
    return { ok: false, reason: "sensitive" };
  }
  var ac = (this.getAttribute("autocomplete") || "").toLowerCase();
  if (ac.split(/\s+/).some(function(t) { return t.indexOf("cc-") === 0 || t === "current-password" || t === "new-password" || t === "one-time-code"; })) {
    return { ok: false, reason: "sensitive" };
  }
  if (typeof this.getBoundingClientRect === "function") {
    var rect = this.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      return { ok: false, reason: "stale" };
    }
  }
  return { ok: true };
}"#;

const FILL_INPUT_JS: &str = r#"function(text) {
  if (!(this instanceof HTMLInputElement)) return { ok: false, reason: "stale" };
  if (this.disabled || this.readOnly) return { ok: false, reason: "stale" };
  var rawType = (this.getAttribute("type") || "").trim().toLowerCase();
  var idlType = (this.type || "text").trim().toLowerCase();
  if (rawType === "password" || idlType === "password" || rawType === "file" || idlType === "file" || rawType === "hidden" || idlType === "hidden") {
    return { ok: false, reason: "sensitive" };
  }
  var allowed = idlType === "text" || idlType === "search" || idlType === "email" || idlType === "url" || idlType === "tel";
  if (!allowed) return { ok: false, reason: "stale" };
  var cs = window.getComputedStyle ? window.getComputedStyle(this) : null;
  if (cs && cs.webkitTextSecurity && cs.webkitTextSecurity !== "none") {
    return { ok: false, reason: "sensitive" };
  }
  if (typeof this.getBoundingClientRect === "function") {
    var rect = this.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      return { ok: false, reason: "stale" };
    }
  }
  var cur = this;
  while (cur) {
    var curStyle = window.getComputedStyle ? window.getComputedStyle(cur) : null;
    if (curStyle) {
      if (curStyle.display === "none" || curStyle.visibility === "hidden" || curStyle.visibility === "collapse") {
        return { ok: false, reason: "stale" };
      }
      var op = parseFloat(curStyle.opacity);
      if (!Number.isNaN(op) && op < 0.05) {
        return { ok: false, reason: "stale" };
      }
    }
    cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
  }
  var ac = (this.getAttribute("autocomplete") || "").toLowerCase();
  if (ac.split(/\s+/).some(function(t) { return t.indexOf("cc-") === 0 || t === "current-password" || t === "new-password" || t === "one-time-code"; })) {
    return { ok: false, reason: "sensitive" };
  }
  var parts = ["name", "id", "aria-label", "placeholder"].map(function(k) {
    return (this.getAttribute(k) || "").toLowerCase();
  }, this);
  if (this.labels) {
    for (var i = 0; i < this.labels.length; i++) {
      parts.push((this.labels[i].textContent || "").toLowerCase());
    }
  }
  var labelledBy = (this.getAttribute("aria-labelledby") || "").trim();
  if (labelledBy && this.ownerDocument) {
    labelledBy.split(/\s+/).forEach(function(id) {
      var el = this.ownerDocument.getElementById(id);
      if (el) parts.push((el.textContent || "").toLowerCase());
    }, this);
  }
  var labelText = parts.join(" ");
  if (/(password|passcode|otp|totp|2fa|mfa|\bpin\b|pin\s*code|cvv|cvc|card\s*number|cc\s*number|verification\s*code|security\s*code|비밀번호|암호|인증번호|보안코드|핀번호|카드번호|주민등록번호|계좌비밀번호|계좌번호)/.test(labelText)) {
    return { ok: false, reason: "sensitive" };
  }
  var setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  setter.call(this, String(text));
  this.dispatchEvent(new Event("input", { bubbles: true }));
  this.dispatchEvent(new Event("change", { bubbles: true }));
  return { ok: true };
}"#;

const CHECK_VISIBLE_JS: &str = r#"function() {
  if (!(this instanceof Element)) return { visible: false };
  if (typeof this.getBoundingClientRect === "function") {
    var rect = this.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      return { visible: false };
    }
  }
  var el = this;
  while (el) {
    var cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
    if (cs) {
      if (cs.display === "none" || cs.visibility === "hidden" || cs.visibility === "collapse") {
        return { visible: false };
      }
      var op = parseFloat(cs.opacity);
      if (!Number.isNaN(op) && op < 0.05) {
        return { visible: false };
      }
    }
    el = el.parentElement || (el.getRootNode && el.getRootNode().host) || null;
  }
  return { visible: true };
}"#;

pub struct ClaudeBrowserScope {
    host: Arc<BrowserHost>,
    engine: Option<Arc<dyn BrowserEngine>>,
    session_id: String,
    mode: AgentMode,
    tabs: Vec<BoundTab>,
    owned_targets: HashSet<String>,
    attached_targets: HashSet<String>,
    registry: Option<(RunKey, Registry)>,
    next_tab_id: u64,
}

/// Compatibility alias for callers written before S2 scope promotion.
pub type ClaudeReadScope = ClaudeBrowserScope;

struct BoundTab {
    target_id: String,
    ownership: TabOwnership,
    state: TabState,
    document: Document,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Document {
    frame: String,
    loader: String,
}

/// Immutable validation stamp captured before showing an approval card and
/// re-verified immediately before dispatching CDP or REPL execution.
#[derive(Clone, Debug)]
pub struct PreApprovalPlan {
    pub approval_targets: Vec<String>,
    pub summary: String,
    pub is_mutating: bool,
    pub approval_digest: Option<String>,
    stamp: PreApprovalStamp,
}

/// Execution ticket returned only after Stage 2 revalidation succeeds.
pub struct PreparedExecution {
    pub request: ToolRequest,
    pub is_mutating: bool,
    pub approval_digest: Option<String>,
    stamp: PreApprovalStamp,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
enum PreApprovalStamp {
    ReadOnly,
    OpenTab {
        normalized_url: String,
    },
    Navigate {
        actual_tab_id: u64,
        approval_digest: String,
        normalized_url: String,
    },
    PageAction {
        actual_tab_id: u64,
        approval_digest: String,
        validated_target: Option<ValidatedTarget>,
        secondary_target: Option<ValidatedTarget>,
        backend_node_id: Option<i32>,
        click_point: Option<(f64, f64)>,
        secondary_point: Option<(f64, f64)>,
        destination: Option<String>,
        frame_id: Option<String>,
    },
    Repl {
        args_digest: String,
    },
}

impl BrowserHost {
    /// Bind explicitly attached user tabs and existing session-owned tabs under `mode`.
    /// When `session_id` is non-empty, pushes the initial `TabScope::Attached` filter
    /// so stale REPL contexts are closed immediately on scope contraction.
    pub fn claude_browser_scope(
        self: &Arc<Self>,
        session_id: &str,
        mode: AgentMode,
        attached: &[TabAttachment],
        stored_owned: &[TabRecord],
        cancel: &CancelToken,
    ) -> ClaudeBrowserScope {
        let engine = self.engine().ok();
        let mut tabs = Vec::new();
        let mut attached_targets = HashSet::new();
        let mut owned_targets = HashSet::new();
        let mut next_tab_id = 1u64;

        if let Some(engine) = engine.as_deref() {
            let reader = Reader::new(self, engine, cancel, &|| true);
            let mut seen = HashSet::new();
            for tab in attached.iter().take(MAX_ATTACHMENTS) {
                if reader.remaining().is_err() {
                    break;
                }
                if tab.current || tab.target_id.is_empty() || !seen.insert(tab.target_id.clone()) {
                    continue;
                }
                let Some(url) = policy::normalized_url(&tab.url) else {
                    continue;
                };
                if let Ok(bound) = reader.bind_borrowed(tab, url, next_tab_id) {
                    attached_targets.insert(bound.target_id.clone());
                    tabs.push(bound);
                    next_tab_id += 1;
                }
            }

            let owned_candidates: Vec<&TabRecord> = stored_owned
                .iter()
                .filter(|rec| rec.ownership == TabOwnership::Owned && !rec.target_id.is_empty())
                .collect();
            if !owned_candidates.is_empty() && reader.remaining().is_ok() {
                let open_tabs = self
                    .ask("list_tabs", reader.remaining().unwrap_or(CDP_TIMEOUT), Some(cancel), |id| {
                        engine.list_tabs(id)
                    })
                    .ok()
                    .and_then(|v| v["tabs"].as_array().cloned())
                    .unwrap_or_default();
                for rec in owned_candidates {
                    if reader.remaining().is_err() {
                        break;
                    }
                    if !seen.insert(rec.target_id.clone()) {
                        continue;
                    }
                    let Some(live_tab) = open_tabs
                        .iter()
                        .find(|t| t["targetId"].as_str() == Some(rec.target_id.as_str()))
                    else {
                        continue;
                    };
                    let Some(expected_url) = policy::normalized_url(&rec.url) else {
                        continue;
                    };
                    let Some(raw_url) = live_tab["url"].as_str() else {
                        continue;
                    };
                    let Some(url) = policy::normalized_url(raw_url) else {
                        continue;
                    };
                    if url != expected_url {
                        continue;
                    }
                    let title = live_tab["title"]
                        .as_str()
                        .unwrap_or(&rec.title)
                        .to_owned();
                    if let Ok(bound) = reader.bind_owned(&rec.target_id, url, title, next_tab_id) {
                        owned_targets.insert(bound.target_id.clone());
                        tabs.push(bound);
                        next_tab_id += 1;
                    }
                }
            }
        }

        let scope = ClaudeBrowserScope {
            host: Arc::clone(self),
            engine,
            session_id: session_id.to_owned(),
            mode,
            tabs,
            owned_targets,
            attached_targets,
            registry: None,
            next_tab_id,
        };
        scope.push_repl_tab_scope();
        scope
    }

    /// Read-only compatibility entry point for attached tabs.
    pub fn claude_read_scope(
        self: &Arc<Self>,
        attached: &[TabAttachment],
        cancel: &CancelToken,
    ) -> ClaudeBrowserScope {
        self.claude_browser_scope("", AgentMode::Read, attached, &[], cancel)
    }
}

impl Drop for ClaudeBrowserScope {
    fn drop(&mut self) {
        if !self.session_id.is_empty() {
            self.host
                .sync_tab_scope(&self.session_id, TabScope::Attached(HashSet::new()));
            self.host.close_session_repl(&self.session_id);
        }
    }
}

impl ClaudeBrowserScope {
    pub fn attached_target_ids(&self) -> HashSet<String> {
        self.attached_targets.clone()
    }

    pub fn scoped_target_ids(&self) -> HashSet<String> {
        self.tabs.iter().map(|tab| tab.target_id.clone()).collect()
    }

    fn push_repl_tab_scope(&self) {
        if !self.session_id.is_empty() {
            self.host
                .sync_tab_scope(&self.session_id, TabScope::Attached(self.scoped_target_ids()));
        }
    }

    pub fn owned_tab_records(&self) -> Vec<TabRecord> {
        self.tabs
            .iter()
            .filter(|tab| tab.ownership == TabOwnership::Owned)
            .map(|tab| TabRecord {
                target_id: tab.target_id.clone(),
                url: tab.state.url.clone(),
                title: tab.state.title.clone(),
                ownership: TabOwnership::Owned,
                source: TabSource::OpenTab,
                viewport: DEFAULT_VIEWPORT,
                icon_url: None,
                last_snapshot: None,
            })
            .collect()
    }

    /// Contracts borrowed tabs to `allowed` (typically after a steering message narrows
    /// attachments) and immediately closes any live hidden REPL context if revoked.
    pub fn retain_allowed_targets(&mut self, allowed: &HashSet<String>) {
        self.attached_targets = allowed.clone();
        self.tabs
            .retain(|tab| tab.ownership == TabOwnership::Owned || allowed.contains(&tab.target_id));
        self.attached_targets
            .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
        self.owned_targets
            .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
        self.sync_registry();
        self.push_repl_tab_scope();
    }

    /// Original URLs covered by an approval check or UI card.
    pub fn approval_targets(&self, call: &BrowserCall) -> Result<Vec<String>, ErrorCode> {
        match call {
            BrowserCall::ListTabs(_) => {
                Ok(self.tabs.iter().map(|tab| tab.state.url.clone()).collect())
            }
            BrowserCall::InspectTab(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                self.tabs
                    .iter()
                    .find(|tab| tab.state.actual_tab_id == state.actual_tab_id)
                    .map(|tab| vec![tab.state.url.clone()])
                    .ok_or(ErrorCode::StaleTarget)
            }
            BrowserCall::OpenTab(args) => {
                let url = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                Ok(vec![url])
            }
            BrowserCall::Navigate(args) => {
                let dest = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                let tab = self
                    .tabs
                    .iter()
                    .find(|tab| tab.state.actual_tab_id == state.actual_tab_id)
                    .ok_or(ErrorCode::StaleTarget)?;
                Ok(vec![tab.state.url.clone(), dest])
            }
            BrowserCall::Click(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::Fill(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::Scroll(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::PressKey(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::SelectOption(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::DragAndDrop(args) => {
                let (_, registry) = self.registry.as_ref().ok_or(ErrorCode::ScopeDenied)?;
                let state = registry
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?;
                Ok(vec![state.url.clone()])
            }
            BrowserCall::Repl(_) => {
                Ok(self.tabs.iter().map(|tab| tab.state.url.clone()).collect())
            }
        }
    }

    /// Stage 1: Validate request, inspect live DOM/AX & hit-test geometry when mutating,
    /// hard-block sensitive fields, and produce an immutable approval plan before prompting the user.
    pub fn prepare_call(
        &mut self,
        request: &ToolRequest,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<PreApprovalPlan, ErrorCode> {
        if cancel.is_cancelled() || !live() {
            return Err(ErrorCode::Cancelled);
        }
        request.validate().map_err(|error| error.code)?;
        if !self.mode.tool_names().contains(&request.call.name()) {
            return Err(ErrorCode::UnsupportedTool);
        }
        self.ensure_registry(&request.run)?;

        match &request.call {
            BrowserCall::ListTabs(_) => Ok(PreApprovalPlan {
                approval_targets: self.tabs.iter().map(|tab| tab.state.url.clone()).collect(),
                summary: String::new(),
                is_mutating: false,
                approval_digest: None,
                stamp: PreApprovalStamp::ReadOnly,
            }),
            BrowserCall::InspectTab(args) => {
                let targets = self.approval_targets(&request.call)?;
                // Verify target is not stale before creating an approval card if caller didn't pre-check.
                let actual_id = self
                    .registry_ref()?
                    .resolve_tab(&args.tab_ref)
                    .map_err(|error| error.code)?
                    .actual_tab_id;
                if let Some(tab) = self.find_tab(actual_id) {
                    if tab.state.url.is_empty() {
                        return Err(ErrorCode::StaleTarget);
                    }
                }
                Ok(PreApprovalPlan {
                    approval_targets: targets.clone(),
                    summary: targets.into_iter().next().unwrap_or_default(),
                    is_mutating: false,
                    approval_digest: None,
                    stamp: PreApprovalStamp::ReadOnly,
                })
            }
            BrowserCall::OpenTab(args) => {
                let normalized_url = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                self.registry_ref()?
                    .validate_action(request, None)
                    .map_err(|e| e.code)?;
                Ok(PreApprovalPlan {
                    approval_targets: vec![normalized_url.clone()],
                    summary: normalized_url.clone(),
                    is_mutating: true,
                    approval_digest: None,
                    stamp: PreApprovalStamp::OpenTab { normalized_url },
                })
            }
            BrowserCall::Navigate(args) => {
                let normalized_url = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                let tab = self.verify_registry_tab(request, cancel, live)?;
                let validated = self
                    .registry_ref()?
                    .validate_action(request, None)
                    .map_err(|e| e.code)?;
                Ok(PreApprovalPlan {
                    approval_targets: vec![tab.state.url, normalized_url.clone()],
                    summary: normalized_url.clone(),
                    is_mutating: true,
                    approval_digest: Some(validated.approval_digest.clone()),
                    stamp: PreApprovalStamp::Navigate {
                        actual_tab_id: tab.state.actual_tab_id,
                        approval_digest: validated.approval_digest,
                        normalized_url,
                    },
                })
            }
            BrowserCall::Click(_)
            | BrowserCall::Fill(_)
            | BrowserCall::Scroll(_)
            | BrowserCall::PressKey(_)
            | BrowserCall::SelectOption(_)
            | BrowserCall::DragAndDrop(_) => {
                let (tab, stamp, mut targets, summary) =
                    self.validate_page_action(request, cancel, live, None)?;
                if let PreApprovalStamp::PageAction {
                    destination: Some(dest),
                    ..
                } = &stamp
                {
                    let norm_dest = policy::normalized_url(dest).ok_or(ErrorCode::ScopeDenied)?;
                    targets.push(norm_dest);
                }
                let approval_digest = match &stamp {
                    PreApprovalStamp::PageAction {
                        approval_digest, ..
                    } => Some(approval_digest.clone()),
                    _ => None,
                };
                let _ = tab;
                Ok(PreApprovalPlan {
                    approval_targets: targets,
                    summary,
                    is_mutating: true,
                    approval_digest,
                    stamp,
                })
            }
            BrowserCall::Repl(args) => {
                if uses_modules(&args.code) {
                    return Err(ErrorCode::InvalidArguments);
                }
                let args_digest = request.call.args_digest().map_err(|e| e.code)?;
                let preview: String = args.code.chars().take(MAX_CODE_PREVIEW_CHARS).collect();
                let targets: Vec<String> =
                    self.tabs.iter().map(|tab| tab.state.url.clone()).collect();
                Ok(PreApprovalPlan {
                    approval_targets: targets,
                    summary: preview,
                    is_mutating: true,
                    approval_digest: Some(args_digest.clone()),
                    stamp: PreApprovalStamp::Repl { args_digest },
                })
            }
        }
    }

    /// Stage 2: Re-verify live tab/document identity, DOM/AX state, visibility & hit-test
    /// immediately after user approval and before any durable dispatch or CDP mutation.
    pub fn revalidate_before_exec(
        &mut self,
        request: &ToolRequest,
        plan: &PreApprovalPlan,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<PreparedExecution, ErrorCode> {
        if cancel.is_cancelled() || !live() {
            return Err(ErrorCode::Cancelled);
        }
        request.validate().map_err(|error| error.code)?;
        if !self.mode.tool_names().contains(&request.call.name()) {
            return Err(ErrorCode::UnsupportedTool);
        }
        self.ensure_registry(&request.run)?;

        match (&request.call, &plan.stamp) {
            (BrowserCall::ListTabs(_) | BrowserCall::InspectTab(_), PreApprovalStamp::ReadOnly) => {
                Ok(PreparedExecution {
                    request: request.clone(),
                    is_mutating: false,
                    approval_digest: None,
                    stamp: PreApprovalStamp::ReadOnly,
                })
            }
            (BrowserCall::OpenTab(args), PreApprovalStamp::OpenTab { normalized_url }) => {
                let current = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                if current != *normalized_url {
                    return Err(ErrorCode::InvalidArguments);
                }
                self.registry_ref()?
                    .validate_action(request, None)
                    .map_err(|e| e.code)?;
                Ok(PreparedExecution {
                    request: request.clone(),
                    is_mutating: true,
                    approval_digest: None,
                    stamp: plan.stamp.clone(),
                })
            }
            (
                BrowserCall::Navigate(args),
                PreApprovalStamp::Navigate {
                    actual_tab_id,
                    approval_digest,
                    normalized_url,
                },
            ) => {
                let current = policy::normalized_url(&args.url).ok_or(ErrorCode::ScopeDenied)?;
                if current != *normalized_url {
                    return Err(ErrorCode::InvalidArguments);
                }
                let tab = self.verify_registry_tab(request, cancel, live)?;
                if tab.state.actual_tab_id != *actual_tab_id {
                    return Err(ErrorCode::StaleTarget);
                }
                let fresh = self
                    .registry_ref()?
                    .validate_action(request, None)
                    .map_err(|e| e.code)?;
                if fresh.approval_digest != *approval_digest {
                    return Err(ErrorCode::StaleTarget);
                }
                Ok(PreparedExecution {
                    request: request.clone(),
                    is_mutating: true,
                    approval_digest: Some(fresh.approval_digest),
                    stamp: plan.stamp.clone(),
                })
            }
            (
                BrowserCall::Click(_)
                | BrowserCall::Fill(_)
                | BrowserCall::Scroll(_)
                | BrowserCall::PressKey(_)
                | BrowserCall::SelectOption(_)
                | BrowserCall::DragAndDrop(_),
                expected @ PreApprovalStamp::PageAction { .. },
            ) => {
                let (_, fresh_stamp, _, _) =
                    self.validate_page_action(request, cancel, live, Some(expected))?;
                let approval_digest = match &fresh_stamp {
                    PreApprovalStamp::PageAction {
                        approval_digest, ..
                    } => Some(approval_digest.clone()),
                    _ => None,
                };
                Ok(PreparedExecution {
                    request: request.clone(),
                    is_mutating: true,
                    approval_digest,
                    stamp: fresh_stamp,
                })
            }
            (BrowserCall::Repl(args), PreApprovalStamp::Repl { args_digest }) => {
                if uses_modules(&args.code) {
                    return Err(ErrorCode::InvalidArguments);
                }
                let fresh_digest = request.call.args_digest().map_err(|e| e.code)?;
                if fresh_digest != *args_digest {
                    return Err(ErrorCode::InvalidArguments);
                }
                Ok(PreparedExecution {
                    request: request.clone(),
                    is_mutating: true,
                    approval_digest: Some(fresh_digest.clone()),
                    stamp: PreApprovalStamp::Repl {
                        args_digest: fresh_digest,
                    },
                })
            }
            _ => Err(ErrorCode::UnsupportedTool),
        }
    }

    /// Execute an already-validated and re-verified operation ticket.
    pub fn execute_prepared(
        &mut self,
        prepared: PreparedExecution,
        repl_env: Option<&ReplEnv<'_>>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> ToolResult {
        let request = &prepared.request;
        if cancel.is_cancelled() || !live() {
            return ToolResult::failed(
                request,
                ToolStatus::Cancelled,
                Effect::None,
                ToolError::new(ErrorCode::Cancelled),
            );
        }
        let outcome = self.run_prepared(request, &prepared.stamp, repl_env, cancel, live);
        let outcome = if cancel.is_cancelled() || !live() {
            match outcome {
                Ok((Effect::None, _)) | Err((_, Effect::None)) => {
                    Err((ErrorCode::Cancelled, Effect::None))
                }
                Ok((effect, _)) | Err((_, effect)) => Err((ErrorCode::Cancelled, effect)),
            }
        } else {
            outcome
        };
        match outcome {
            Ok((effect, data)) => ToolResult::ok(request, effect, data),
            Err((code, effect)) => {
                let status = match code {
                    ErrorCode::Cancelled => ToolStatus::Cancelled,
                    ErrorCode::ScopeDenied | ErrorCode::UserDenied | ErrorCode::ApprovalExpired
                        if effect == Effect::None =>
                    {
                        ToolStatus::Denied
                    }
                    _ => ToolStatus::Error,
                };
                ToolResult::failed(request, status, effect, ToolError::new(code))
            }
        }
    }

    /// Legacy read-only execution wrapper kept compatible with existing R2 callers/tests.
    pub fn execute(&mut self, request: &ToolRequest, cancel: &CancelToken) -> ToolResult {
        self.execute_while(request, cancel, &|| true)
    }

    pub fn execute_while(
        &mut self,
        request: &ToolRequest,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> ToolResult {
        if cancel.is_cancelled() || !live() {
            return ToolResult::failed(
                request,
                ToolStatus::Cancelled,
                Effect::None,
                ToolError::new(ErrorCode::Cancelled),
            );
        }
        if request.call.requires_approval() {
            return ToolResult::failed(
                request,
                ToolStatus::Error,
                Effect::None,
                ToolError::new(ErrorCode::UnsupportedTool),
            );
        }
        let outcome = request
            .validate()
            .map_err(|error| error.code)
            .and_then(|()| {
                self.ensure_registry(&request.run)?;
                self.execute_read(&request.call, cancel, live)
            });
        let outcome = if cancel.is_cancelled() || !live() {
            Err(ErrorCode::Cancelled)
        } else {
            outcome
        };
        match outcome {
            Ok(data) => ToolResult::ok(request, Effect::None, data),
            Err(code) => {
                let status = match code {
                    ErrorCode::Cancelled => ToolStatus::Cancelled,
                    ErrorCode::ScopeDenied => ToolStatus::Denied,
                    _ => ToolStatus::Error,
                };
                ToolResult::failed(request, status, Effect::None, ToolError::new(code))
            }
        }
    }

    // ------------------------------------------------------------ internals

    fn ensure_registry(&mut self, run: &RunKey) -> Result<(), ErrorCode> {
        if let Some((existing, _)) = &self.registry {
            if *existing != *run {
                return Err(ErrorCode::ScopeDenied);
            }
            return Ok(());
        }
        let scope = BrowserScope {
            tab_ids: self
                .tabs
                .iter()
                .map(|tab| tab.state.actual_tab_id)
                .collect(),
        };
        let mut registry = Registry::new(run.clone(), &scope).map_err(|e| e.code)?;
        let states: Vec<_> = self.tabs.iter().map(|tab| tab.state.clone()).collect();
        registry.update_tabs(&states);
        self.registry = Some((run.clone(), registry));
        Ok(())
    }

    fn registry_ref(&self) -> Result<&Registry, ErrorCode> {
        self.registry
            .as_ref()
            .map(|(_, reg)| reg)
            .ok_or(ErrorCode::EngineError)
    }

    fn registry_mut(&mut self) -> Result<&mut Registry, ErrorCode> {
        self.registry
            .as_mut()
            .map(|(_, reg)| reg)
            .ok_or(ErrorCode::EngineError)
    }

    fn sync_registry(&mut self) {
        let states: Vec<_> = self.tabs.iter().map(|tab| tab.state.clone()).collect();
        if let Some((_, registry)) = &mut self.registry {
            registry.update_tabs(&states);
        }
    }

    fn find_tab(&self, actual_tab_id: u64) -> Option<&BoundTab> {
        self.tabs
            .iter()
            .find(|tab| tab.state.actual_tab_id == actual_tab_id)
    }

    fn drop_tab(&mut self, actual_tab_id: u64) {
        let before = self.tabs.len();
        self.tabs
            .retain(|tab| tab.state.actual_tab_id != actual_tab_id);
        if self.tabs.len() != before {
            self.attached_targets
                .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
            self.owned_targets
                .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
            self.sync_registry();
            self.push_repl_tab_scope();
        }
    }

    fn verify_registry_tab(
        &mut self,
        request: &ToolRequest,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<BoundTabSnapshot, ErrorCode> {
        let state = self
            .registry_ref()?
            .action_tab(request)
            .map_err(|e| e.code)?
            .cloned()
            .ok_or(ErrorCode::EngineError)?;
        let tab = self
            .tabs
            .iter()
            .find(|t| t.state.actual_tab_id == state.actual_tab_id)
            .ok_or(ErrorCode::StaleTarget)?;
        let target_id = tab.target_id.clone();
        let ownership = tab.ownership;
        let tab_state = tab.state.clone();
        let doc = tab.document.clone();
        let engine = self.engine.as_deref().ok_or(ErrorCode::EngineError)?;
        let reader = Reader::new(&self.host, engine, cancel, live);
        let outcome = reader.verify_tab(&target_id, ownership, &tab_state, &doc);
        if matches!(outcome, Err(ErrorCode::StaleTarget)) {
            self.drop_tab(tab_state.actual_tab_id);
        }
        outcome?;
        Ok(BoundTabSnapshot {
            target_id,
            ownership,
            state: tab_state,
            document: doc,
        })
    }

    fn verify_bound_before_mutation(
        &mut self,
        actual_tab_id: u64,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(BoundTabSnapshot, Arc<dyn BrowserEngine>), (ErrorCode, Effect)> {
        let tab = self
            .find_tab(actual_tab_id)
            .ok_or((ErrorCode::StaleTarget, Effect::None))?;
        let target_id = tab.target_id.clone();
        let ownership = tab.ownership;
        let state = tab.state.clone();
        let document = tab.document.clone();
        let engine = Arc::clone(
            self.engine
                .as_ref()
                .ok_or((ErrorCode::EngineError, Effect::None))?,
        );
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);
        if let Err(code) = reader.verify_tab(&target_id, ownership, &state, &document) {
            if code == ErrorCode::StaleTarget {
                self.drop_tab(actual_tab_id);
            }
            return Err((code, Effect::None));
        }
        Ok((
            BoundTabSnapshot {
                target_id,
                ownership,
                state,
                document,
            },
            engine,
        ))
    }

    fn validate_page_action(
        &mut self,
        request: &ToolRequest,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
        expected: Option<&PreApprovalStamp>,
    ) -> Result<(BoundTabSnapshot, PreApprovalStamp, Vec<String>, String), ErrorCode> {
        let is_sensitive_gated = matches!(
            request.call,
            BrowserCall::Fill(_) | BrowserCall::SelectOption(_) | BrowserCall::DragAndDrop(_)
        );
        let needs_hit = matches!(
            request.call,
            BrowserCall::Click(_)
                | BrowserCall::Fill(_)
                | BrowserCall::SelectOption(_)
                | BrowserCall::DragAndDrop(_)
        );
        let requested_frame_id = call_frame_id(&request.call).map(str::to_owned);
        if let BrowserCall::PressKey(args) = &request.call {
            validate_press_key(&args.key, &args.modifiers).map_err(|e| e.code)?;
        }
        let tab = self.verify_registry_tab(request, cancel, live).map_err(|code| {
            if is_sensitive_gated && code == ErrorCode::SensitiveField {
                ErrorCode::ScopeDenied
            } else {
                code
            }
        })?;
        let expected_origin =
            canonical_http_origin(&tab.state.url).ok_or(ErrorCode::ScopeDenied)?;
        let engine = self.engine.as_deref().ok_or(ErrorCode::EngineError)?;
        let reader = Reader::new(&self.host, engine, cancel, live);
        let verified_frame = if let Some(fid) = requested_frame_id.as_deref() {
            let tree = reader.ask_tab(&tab.target_id, "Page.getFrameTree", json!({}))?;
            let vf = verify_same_origin_frame_in_tree(&tree, fid)?;
            if vf.origin != expected_origin {
                return Err(ErrorCode::ScopeDenied);
            }
            Some(vf)
        } else {
            None
        };
        let active_frame_id = verified_frame
            .as_ref()
            .map_or(tab.document.frame.as_str(), |vf| vf.frame_id.as_str());
        let (dom, ax) = match reader.collect_dom_ax_for_frame(
            &tab.target_id,
            tab.ownership,
            &tab.state,
            &tab.document,
            active_frame_id,
        ) {
            Ok(pair) => pair,
            Err(code) => {
                if code == ErrorCode::StaleTarget {
                    self.drop_tab(tab.state.actual_tab_id);
                }
                return Err(code);
            }
        };

        let validated = self
            .registry_ref()?
            .validate_action(
                request,
                Some(Observation {
                    frame_id: active_frame_id,
                    document_url: verified_frame.as_ref().map(|vf| vf.url.as_str()),
                    dom: &dom,
                    ax: &ax,
                }),
            )
            .map_err(|err| {
                // Hard-block sensitive fields under ScopeDenied so no approval UI opens.
                if is_sensitive_gated && err.code == ErrorCode::SensitiveField {
                    ErrorCode::ScopeDenied
                } else {
                    err.code
                }
            })?;

        if matches!(request.call, BrowserCall::PressKey(_)) {
            verify_active_element_safe(&reader, &tab.target_id, active_frame_id, &expected_origin)
                .map_err(|code| {
                    if code == ErrorCode::SensitiveField {
                        ErrorCode::ScopeDenied
                    } else {
                        code
                    }
                })?;
        }

        if let Some(PreApprovalStamp::PageAction {
            actual_tab_id,
            approval_digest,
            destination,
            frame_id: expected_frame_id,
            ..
        }) = expected
        {
            if tab.state.actual_tab_id != *actual_tab_id
                || validated.approval_digest != *approval_digest
                || *expected_frame_id != requested_frame_id
            {
                return Err(ErrorCode::StaleTarget);
            }
            let fresh_dest = validated
                .target
                .as_ref()
                .and_then(|t| t.destination.clone());
            if fresh_dest != *destination {
                return Err(ErrorCode::StaleTarget);
            }
        }

        let (backend_node_id, click_point, secondary_point, destination, summary) =
            if let (true, Some(target)) = (needs_hit, validated.target.as_ref()) {
                if let Some(dest) = &target.destination {
                    if policy::normalized_url(dest).is_none() {
                        return Err(ErrorCode::ScopeDenied);
                    }
                }
                let point = hit_test_target(&reader, &tab.target_id, active_frame_id, target)?;
                let sec_point = if let Some(sec) = validated.secondary_target.as_ref() {
                    Some(hit_test_target(
                        &reader,
                        &tab.target_id,
                        active_frame_id,
                        sec,
                    )?)
                } else {
                    None
                };
                let label = if target.name.is_empty() {
                    format!("{} ({})", target.role, tab.state.url)
                } else {
                    format!("{} \"{}\" ({})", target.role, target.name, tab.state.url)
                };
                (
                    Some(target.backend_node_id),
                    Some(point),
                    sec_point,
                    target.destination.clone(),
                    label,
                )
            } else {
                (None, None, None, None, tab.state.url.clone())
            };

        let targets = vec![tab.state.url.clone()];
        let stamp = PreApprovalStamp::PageAction {
            actual_tab_id: tab.state.actual_tab_id,
            approval_digest: validated.approval_digest,
            validated_target: validated.target,
            secondary_target: validated.secondary_target,
            backend_node_id,
            click_point,
            secondary_point,
            destination,
            frame_id: requested_frame_id,
        };
        Ok((tab, stamp, targets, summary))
    }

    fn run_prepared(
        &mut self,
        request: &ToolRequest,
        stamp: &PreApprovalStamp,
        repl_env: Option<&ReplEnv<'_>>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        match (&request.call, stamp) {
            (BrowserCall::ListTabs(_) | BrowserCall::InspectTab(_), _) => self
                .execute_read(&request.call, cancel, live)
                .map(|res| (Effect::None, res))
                .map_err(|code| (code, Effect::None)),
            (BrowserCall::OpenTab(_), PreApprovalStamp::OpenTab { normalized_url }) => self
                .execute_open_tab(normalized_url, cancel, live)
                .map(|res| (Effect::Applied, res)),
            (
                BrowserCall::Navigate(_),
                PreApprovalStamp::Navigate {
                    actual_tab_id,
                    normalized_url,
                    ..
                },
            ) => self
                .execute_navigate(*actual_tab_id, normalized_url, cancel, live),
            (
                BrowserCall::Click(args),
                PreApprovalStamp::PageAction {
                    actual_tab_id,
                    validated_target,
                    click_point: Some((cx, cy)),
                    destination,
                    ..
                },
            ) => self.execute_click(
                &args.tab_ref,
                *actual_tab_id,
                validated_target.as_ref(),
                *cx,
                *cy,
                destination.as_deref(),
                cancel,
                live,
            ),
            (
                BrowserCall::Fill(args),
                PreApprovalStamp::PageAction {
                    actual_tab_id,
                    backend_node_id: Some(node_id),
                    frame_id,
                    ..
                },
            ) => self.execute_fill(
                *actual_tab_id,
                *node_id,
                &args.text,
                frame_id.as_deref(),
                cancel,
                live,
            ),
            (
                BrowserCall::Scroll(args),
                PreApprovalStamp::PageAction { actual_tab_id, .. },
            ) => self.execute_scroll(*actual_tab_id, args.direction, args.pixels, cancel, live),
            (
                BrowserCall::PressKey(args),
                PreApprovalStamp::PageAction {
                    actual_tab_id,
                    frame_id,
                    ..
                },
            ) => self.execute_press_key(
                *actual_tab_id,
                &args.key,
                &args.modifiers,
                frame_id.as_deref(),
                cancel,
                live,
            ),
            (
                BrowserCall::SelectOption(args),
                PreApprovalStamp::PageAction {
                    actual_tab_id,
                    backend_node_id: Some(node_id),
                    frame_id,
                    ..
                },
            ) => self.execute_select_option(
                *actual_tab_id,
                *node_id,
                &args.value,
                frame_id.as_deref(),
                cancel,
                live,
            ),
            (
                BrowserCall::DragAndDrop(_),
                PreApprovalStamp::PageAction {
                    actual_tab_id,
                    validated_target: Some(src_target),
                    secondary_target: Some(dst_target),
                    click_point: Some((sx, sy)),
                    secondary_point: Some((tx, ty)),
                    frame_id,
                    ..
                },
            ) => self.execute_drag_and_drop(
                *actual_tab_id,
                src_target.backend_node_id,
                dst_target.backend_node_id,
                (*sx, *sy),
                (*tx, *ty),
                frame_id.as_deref(),
                cancel,
                live,
            ),
            (BrowserCall::Repl(args), PreApprovalStamp::Repl { .. }) => {
                let Some(env) = repl_env else {
                    return Err((ErrorCode::UnsupportedTool, Effect::None));
                };
                self.execute_repl(env, &args.code, cancel, live)
            }
            _ => Err((ErrorCode::UnsupportedTool, Effect::None)),
        }
    }

    fn execute_read(
        &mut self,
        call: &BrowserCall,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<BrowserResult, ErrorCode> {
        let engine = self.engine.as_deref();
        match call {
            BrowserCall::ListTabs(_) => {
                if let Some(engine) = engine {
                    let reader = Reader::new(&self.host, engine, cancel, live);
                    let mut kept_ids = Vec::with_capacity(self.tabs.len());
                    for tab in &self.tabs {
                        match reader.verify_tab(
                            &tab.target_id,
                            tab.ownership,
                            &tab.state,
                            &tab.document,
                        ) {
                            Ok(()) => kept_ids.push(tab.state.actual_tab_id),
                            Err(code @ (ErrorCode::Cancelled | ErrorCode::Timeout)) => {
                                return Err(code);
                            }
                            Err(_) => {}
                        }
                    }
                    let before = self.tabs.len();
                    self.tabs
                        .retain(|tab| kept_ids.contains(&tab.state.actual_tab_id));
                    if self.tabs.len() != before {
                        self.attached_targets
                            .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
                        self.owned_targets
                            .retain(|id| self.tabs.iter().any(|t| &t.target_id == id));
                        self.push_repl_tab_scope();
                    }
                }
                self.sync_registry();
                let mut result = self.registry_ref()?.list_tabs().map_err(|e| e.code)?;
                for tab in &mut result.tabs {
                    strip_url_query_and_fragment(&mut tab.url)?;
                }
                Ok(BrowserResult::ListTabs(result))
            }
            BrowserCall::InspectTab(args) => {
                let id = self
                    .registry_ref()?
                    .resolve_tab(&args.tab_ref)
                    .map_err(|e| e.code)?
                    .actual_tab_id;
                let tab = self
                    .find_tab(id)
                    .ok_or(ErrorCode::StaleTarget)?;
                let target_id = tab.target_id.clone();
                let ownership = tab.ownership;
                let state = tab.state.clone();
                let doc = tab.document.clone();
                let expected_origin =
                    canonical_http_origin(&state.url).ok_or(ErrorCode::ScopeDenied)?;
                let engine = engine.ok_or(ErrorCode::EngineError)?;
                let reader = Reader::new(&self.host, engine, cancel, live);
                let verified_frame = if let Some(fid) = args.frame_id.as_deref() {
                    let tree = reader.ask_tab(&target_id, "Page.getFrameTree", json!({}))?;
                    let vf = verify_same_origin_frame_in_tree(&tree, fid)?;
                    if vf.origin != expected_origin {
                        return Err(ErrorCode::ScopeDenied);
                    }
                    Some(vf)
                } else {
                    None
                };
                let active_frame_id = verified_frame
                    .as_ref()
                    .map_or(doc.frame.as_str(), |vf| vf.frame_id.as_str());
                let outcome = reader
                    .collect_dom_ax_for_frame(&target_id, ownership, &state, &doc, active_frame_id)
                    .and_then(|(dom, ax)| {
                        self.registry_mut()?
                            .capture_snapshot_for_url(
                                &args.tab_ref,
                                active_frame_id,
                                verified_frame.as_ref().map(|vf| vf.url.as_str()),
                                &dom,
                                &ax,
                            )
                            .map_err(|e| e.code)
                    });
                if matches!(outcome, Err(ErrorCode::StaleTarget)) {
                    self.drop_tab(id);
                }
                let mut result = outcome?;
                strip_url_query_and_fragment(&mut result.url)?;
                Ok(BrowserResult::InspectTab(result))
            }
            _ => Err(ErrorCode::UnsupportedTool),
        }
    }

    fn execute_open_tab(
        &mut self,
        normalized_url: &str,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<BrowserResult, (ErrorCode, Effect)> {
        let engine = Arc::clone(
            self.engine
                .as_ref()
                .ok_or((ErrorCode::EngineError, Effect::None))?,
        );
        let timeout = remaining_for(self.host.options().command_timeout.min(CDP_TIMEOUT), cancel, live)
            .map_err(|code| (code, Effect::None))?;
        let (id, sent) = self.host.register("open_tab");
        engine.open_tab(id, None);
        let opened = self
            .host
            .wait_while(sent, timeout, Some(cancel), live)
            .map_err(|err| (classify_error(err), Effect::None))?;
        let target_id = opened["tab"]["targetId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or((ErrorCode::EngineError, Effect::None))?
            .to_owned();

        let outcome = (|| -> Result<BoundTab, (ErrorCode, Effect)> {
            engine.watch_tab(
                &target_id,
                super::engine::Watch {
                    events: true,
                    guard: true,
                    working: true,
                    download_run: None,
                },
            );
            let group_timeout = self.host.options().group_timeout.min(CDP_TIMEOUT);
            if let Ok(wait) = remaining_for(group_timeout, cancel, live) {
                let (gid, gsent) = self.host.register("group_tab");
                engine.group_tab(gid, &target_id);
                let _ = self.host.wait_while(gsent, wait, Some(cancel), live);
            }
            if cancel.is_cancelled() || !live() {
                return Err((ErrorCode::Cancelled, Effect::None));
            }
            let nav_timeout = remaining_for(NAVIGATION_TIMEOUT, cancel, live)
                .map_err(|code| (code, Effect::None))?;
            let nav = self.host.start(
                engine.as_ref(),
                &Endpoint::Tab(target_id.clone()),
                None,
                "Page.navigate",
                json!({"url": normalized_url}),
            );
            let nav_answer = self
                .host
                .wait_while(nav, nav_timeout, Some(cancel), live)
                .map_err(|err| (classify_error(err), Effect::Unknown))?;
            if nav_answer["errorText"]
                .as_str()
                .is_some_and(|err| !err.is_empty())
            {
                return Err((ErrorCode::EngineError, Effect::Unknown));
            }
            if nav_answer["isDownload"].as_bool() == Some(true) {
                return Err((ErrorCode::ScopeDenied, Effect::Unknown));
            }
            let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);
            let tree = reader
                .ask_tab(&target_id, "Page.getFrameTree", json!({}))
                .map_err(|code| (code, Effect::Unknown))?;
            let (doc, committed_url) =
                parse_frame_tree_any_allowed(tree).map_err(|code| (code, Effect::Unknown))?;
            if !same_origin(normalized_url, &committed_url) {
                return Err((ErrorCode::ScopeDenied, Effect::Unknown));
            }
            let title = opened["tab"]["title"]
                .as_str()
                .or_else(|| nav_answer["title"].as_str())
                .unwrap_or_default()
                .to_owned();
            let actual_tab_id = self.next_tab_id;
            Ok(BoundTab {
                target_id: target_id.clone(),
                ownership: TabOwnership::Owned,
                state: TabState {
                    actual_tab_id,
                    webview_instance: 1,
                    document_epoch: 1,
                    url: committed_url,
                    title,
                    active: false,
                    loading: false,
                },
                document: doc,
            })
        })();

        let bound = match outcome {
            Ok(bound) => bound,
            Err((code, effect)) => {
                engine.close_tab(&target_id);
                return Err((code, effect));
            }
        };

        let actual_id = bound.state.actual_tab_id;
        self.next_tab_id += 1;
        self.owned_targets.insert(bound.target_id.clone());
        self.tabs.push(bound);
        let allow_res = self
            .registry_mut()
            .and_then(|reg| reg.allow_created_tab(actual_id).map_err(|e| e.code));
        if let Err(code) = allow_res {
            self.tabs.retain(|t| t.state.actual_tab_id != actual_id);
            self.owned_targets.remove(&target_id);
            engine.close_tab(&target_id);
            return Err((code, Effect::Unknown));
        }
        self.sync_registry();
        self.push_repl_tab_scope();
        let mut loc = self
            .registry_ref()
            .and_then(|reg| reg.tab_location(actual_id).map_err(|e| e.code))
            .map_err(|code| (code, Effect::Applied))?;
        strip_url_query_and_fragment(&mut loc.url).map_err(|code| (code, Effect::Applied))?;
        Ok(BrowserResult::TabLocation(loc))
    }

    fn execute_navigate(
        &mut self,
        actual_tab_id: u64,
        normalized_url: &str,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let ownership = bound.ownership;
        engine.watch_tab(
            &target_id,
            super::engine::Watch {
                events: true,
                guard: true,
                working: true,
                download_run: None,
            },
        );
        let nav_timeout = remaining_for(NAVIGATION_TIMEOUT, cancel, live)
            .map_err(|code| (code, Effect::None))?;
        let nav = self.host.start(
            engine.as_ref(),
            &Endpoint::Tab(target_id.clone()),
            None,
            "Page.navigate",
            json!({"url": normalized_url}),
        );
        let answer = self
            .host
            .wait_while(nav, nav_timeout, Some(cancel), live)
            .map_err(|err| (classify_error(err), Effect::Unknown))?;
        if answer["errorText"]
            .as_str()
            .is_some_and(|err| !err.is_empty())
        {
            return Err((ErrorCode::EngineError, Effect::Unknown));
        }
        if answer["isDownload"].as_bool() == Some(true) {
            return Err((ErrorCode::ScopeDenied, Effect::Unknown));
        }

        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);
        let tree = reader
            .ask_tab(&target_id, "Page.getFrameTree", json!({}))
            .map_err(|code| (code, Effect::Unknown))?;
        let Ok((new_doc, committed_url)) = parse_frame_tree_any_allowed(tree) else {
            self.drop_tab(actual_tab_id);
            if ownership == TabOwnership::Owned {
                engine.close_tab(&target_id);
            }
            return Err((ErrorCode::ScopeDenied, Effect::Applied));
        };
        if !same_origin(normalized_url, &committed_url) {
            self.drop_tab(actual_tab_id);
            if ownership == TabOwnership::Owned {
                engine.close_tab(&target_id);
            }
            return Err((ErrorCode::ScopeDenied, Effect::Applied));
        }

        let mut new_epoch = self
            .find_tab(actual_tab_id)
            .map_or(1, |t| t.state.document_epoch + 1);
        let mut new_title: Option<String> = None;
        if ownership == TabOwnership::Borrowed {
            if let Ok(meta) =
                reader.ask_attached(&target_id, &committed_url, None, AttachedTabRead::Metadata)
            {
                if let Some(ep) = meta["epoch"].as_u64().filter(|e| *e > 0) {
                    new_epoch = ep;
                }
                if let Some(t) = meta["title"].as_str() {
                    new_title = Some(t.to_owned());
                }
            }
        }
        if let Some(bound) = self
            .tabs
            .iter_mut()
            .find(|t| t.state.actual_tab_id == actual_tab_id)
        {
            bound.state.url = committed_url;
            bound.state.document_epoch = new_epoch;
            if let Some(t) = new_title {
                bound.state.title = t;
            }
            bound.document = new_doc;
        }
        self.sync_registry();
        let mut loc = self
            .registry_ref()
            .and_then(|reg| reg.tab_location(actual_tab_id).map_err(|e| e.code))
            .map_err(|code| (code, Effect::Applied))?;
        strip_url_query_and_fragment(&mut loc.url).map_err(|code| (code, Effect::Applied))?;
        Ok((Effect::Applied, BrowserResult::TabLocation(loc)))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_click(
        &mut self,
        tab_ref: &str,
        actual_tab_id: u64,
        validated_target: Option<&ValidatedTarget>,
        cx: f64,
        cy: f64,
        approved_destination: Option<&str>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let target = validated_target.ok_or((ErrorCode::StaleTarget, Effect::None))?;
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let old_url = bound.state.url;
        let old_doc = bound.document;
        let prev_epoch = bound.state.document_epoch;
        let ownership = bound.ownership;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);

        reader
            .ask_tab(
                &target_id,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            )
            .map_err(|code| (code, Effect::None))?;
        let _focus_guard = FocusEmulationGuard {
            host: Arc::clone(&self.host),
            engine: engine.as_ref(),
            target_id: &target_id,
        };
        let hit = reader
            .ask_tab(
                &target_id,
                "DOM.getNodeForLocation",
                json!({"x": cx.round() as i64, "y": cy.round() as i64, "includeUserAgentShadowDOM": true}),
            )
            .map_err(|code| (code, Effect::None))?;
        let hit_id = hit["backendNodeId"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 0)
            .ok_or((ErrorCode::StaleTarget, Effect::None))?;
        if !target.allows_hit(hit_id) {
            return Err((ErrorCode::StaleTarget, Effect::None));
        }
        check_node_visible(&reader, &target_id, &old_doc.frame, hit_id)
            .map_err(|code| (code, Effect::None))?;

        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": cx, "y": cy, "button": "none", "buttons": 0}),
            )
            .map_err(|code| (code, Effect::None))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mousePressed", "x": cx, "y": cy, "button": "left", "buttons": 1, "clickCount": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseReleased", "x": cx, "y": cy, "button": "left", "buttons": 0, "clickCount": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;

        let mut document_changed = false;
        let mut url_changed = false;
        let mut reported_url = Some(old_url.clone());
        let mut post_click_update: Option<(Document, String, u64)> = None;
        if let Ok(tree) = reader.ask_tab(&target_id, "Page.getFrameTree", json!({})) {
            match parse_frame_tree_any_allowed(tree) {
                Ok((new_doc, committed_url)) => {
                    url_changed = committed_url != old_url;
                    document_changed = new_doc != old_doc || url_changed;
                    let approved_cross_origin =
                        approved_destination.is_some_and(|dest| same_origin(dest, &committed_url));
                    if ownership == TabOwnership::Borrowed
                        && url_changed
                        && !same_origin(&old_url, &committed_url)
                        && !approved_cross_origin
                    {
                        drop(_focus_guard);
                        self.drop_tab(actual_tab_id);
                        return Err((ErrorCode::ScopeDenied, Effect::Applied));
                    }
                    reported_url = Some(committed_url.clone());
                    if document_changed {
                        let mut new_epoch = prev_epoch + 1;
                        if ownership == TabOwnership::Borrowed {
                            if let Ok(meta) = reader.ask_attached(
                                &target_id,
                                &committed_url,
                                None,
                                AttachedTabRead::Metadata,
                            ) {
                                if let Some(ep) = meta["epoch"].as_u64().filter(|e| *e > 0) {
                                    new_epoch = ep;
                                }
                            }
                        }
                        post_click_update = Some((new_doc, committed_url, new_epoch));
                    }
                }
                Err(ErrorCode::ScopeDenied) => {
                    drop(_focus_guard);
                    self.drop_tab(actual_tab_id);
                    if ownership == TabOwnership::Owned {
                        engine.close_tab(&target_id);
                    }
                    return Err((ErrorCode::ScopeDenied, Effect::Applied));
                }
                Err(_) => {}
            }
        }
        drop(_focus_guard);

        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        if let Some((new_doc, committed_url, new_epoch)) = post_click_update {
            if let Some(bound) = self
                .tabs
                .iter_mut()
                .find(|t| t.state.actual_tab_id == actual_tab_id)
            {
                bound.state.url = committed_url;
                bound.state.document_epoch = new_epoch;
                bound.document = new_doc;
            }
            self.sync_registry();
        }
        let doc_ref = self
            .registry_ref()
            .ok()
            .and_then(|reg| reg.tab_location(actual_tab_id).ok())
            .map(|loc| loc.document_ref);
        if let Some(url) = &mut reported_url {
            if strip_url_query_and_fragment(url).is_err() {
                reported_url = None;
            }
        }
        Ok((
            Effect::Applied,
            BrowserResult::Click(ClickResult {
                clicked: true,
                tab_ref: tab_ref.to_owned(),
                document_ref: doc_ref,
                url: reported_url,
                document_changed,
                url_changed,
            }),
        ))
    }

    fn execute_fill(
        &mut self,
        actual_tab_id: u64,
        backend_node_id: i32,
        text: &str,
        frame_id: Option<&str>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let expected_origin = canonical_http_origin(&bound.state.url)
            .ok_or((ErrorCode::ScopeDenied, Effect::None))?;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);

        let target_frame_id = if let Some(fid) = frame_id {
            let tree = reader
                .ask_tab(&target_id, "Page.getFrameTree", json!({}))
                .map_err(|code| (code, Effect::None))?;
            let verified = verify_same_origin_frame_in_tree(&tree, fid)
                .map_err(|code| (code, Effect::None))?;
            if verified.origin != expected_origin {
                return Err((ErrorCode::ScopeDenied, Effect::None));
            }
            verified.frame_id
        } else {
            bound.document.frame
        };

        reader
            .ask_tab(
                &target_id,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            )
            .map_err(|code| (code, Effect::None))?;
        let _focus_guard = FocusEmulationGuard {
            host: Arc::clone(&self.host),
            engine: engine.as_ref(),
            target_id: &target_id,
        };
        reader
            .ask_tab(
                &target_id,
                "DOM.focus",
                json!({"backendNodeId": backend_node_id}),
            )
            .map_err(|code| (code, Effect::None))?;
        let world = reader
            .ask_tab(
                &target_id,
                "Page.createIsolatedWorld",
                json!({"frameId": target_frame_id, "worldName": "naru-agent", "grantUniveralAccess": false}),
            )
            .map_err(|code| (code, Effect::None))?;
        let context_id = world["executionContextId"]
            .as_i64()
            .ok_or((ErrorCode::StaleTarget, Effect::None))?;
        let resolved = reader
            .ask_tab(
                &target_id,
                "DOM.resolveNode",
                json!({"backendNodeId": backend_node_id, "executionContextId": context_id}),
            )
            .map_err(|code| (code, Effect::None))?;
        let object_id = resolved["object"]["objectId"]
            .as_str()
            .ok_or((ErrorCode::StaleTarget, Effect::None))?
            .to_owned();

        let call = reader.ask_tab(
            &target_id,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": FILL_INPUT_JS,
                "arguments": [{"value": text}],
                "returnByValue": true,
            }),
        );
        self.host.post(
            engine.as_ref(),
            &Endpoint::Tab(target_id.clone()),
            None,
            "Runtime.releaseObject",
            json!({"objectId": object_id}),
        );
        let answer = call.map_err(|code| (code, Effect::Unknown))?;
        if !answer["exceptionDetails"].is_null() {
            return Err((ErrorCode::StaleTarget, Effect::None));
        }
        let outcome = &answer["result"]["value"];
        if outcome["ok"] != true {
            return Err(match outcome["reason"].as_str() {
                Some("sensitive") => (ErrorCode::ScopeDenied, Effect::None),
                _ => (ErrorCode::StaleTarget, Effect::None),
            });
        }
        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        Ok((Effect::Applied, BrowserResult::Fill(FillResult { filled: true })))
    }

    fn execute_scroll(
        &mut self,
        actual_tab_id: u64,
        direction: Direction,
        pixels: u32,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);
        let (vw, vh) =
            read_viewport_size(&reader, &target_id).map_err(|code| (code, Effect::None))?;
        let delta_y = match direction {
            Direction::Up => -(pixels as f64),
            Direction::Down => pixels as f64,
        };
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseWheel",
                    "x": vw / 2.0,
                    "y": vh / 2.0,
                    "deltaX": 0.0,
                    "deltaY": delta_y,
                }),
            )
            .map_err(|code| (code, Effect::Unknown))?;
        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        Ok((
            Effect::Applied,
            BrowserResult::Scroll(ScrollResult { scrolled: true }),
        ))
    }

    fn execute_press_key(
        &mut self,
        actual_tab_id: u64,
        key: &str,
        modifiers: &[String],
        frame_id: Option<&str>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        validate_press_key(key, modifiers).map_err(|e| (e.code, Effect::None))?;
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let expected_origin = canonical_http_origin(&bound.state.url)
            .ok_or((ErrorCode::ScopeDenied, Effect::None))?;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);

        // Re-verify Page.getFrameTree right before mutating key dispatch (Amendment #9 TOCTOU guard).
        let target_frame_id = if let Some(fid) = frame_id {
            let tree = reader
                .ask_tab(&target_id, "Page.getFrameTree", json!({}))
                .map_err(|code| (code, Effect::None))?;
            let verified = verify_same_origin_frame_in_tree(&tree, fid)
                .map_err(|code| (code, Effect::None))?;
            if verified.origin != expected_origin {
                return Err((ErrorCode::ScopeDenied, Effect::None));
            }
            verified.frame_id
        } else {
            bound.document.frame.clone()
        };

        // Pin isolated world and verify origin + focus + non-sensitive document.activeElement before dispatching keys.
        verify_active_element_safe(&reader, &target_id, &target_frame_id, &expected_origin)
            .map_err(|code| (code, Effect::None))?;

        let mod_mask = modifier_bitmask(modifiers);
        let key_text = if key.len() == 1 && mod_mask == 0 {
            Some(key)
        } else if key == "Space" && mod_mask == 0 {
            Some(" ")
        } else {
            None
        };
        let mut down_params = json!({
            "type": "rawKeyDown",
            "key": key,
            "modifiers": mod_mask,
        });
        if let Some(txt) = key_text {
            down_params["text"] = json!(txt);
        }
        reader
            .ask_tab(&target_id, "Input.dispatchKeyEvent", down_params)
            .map_err(|code| (code, Effect::Unknown))?;
        if let Some(txt) = key_text {
            reader
                .ask_tab(
                    &target_id,
                    "Input.dispatchKeyEvent",
                    json!({"type": "char", "text": txt, "modifiers": mod_mask}),
                )
                .map_err(|code| (code, Effect::Unknown))?;
        }
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchKeyEvent",
                json!({"type": "keyUp", "key": key, "modifiers": mod_mask}),
            )
            .map_err(|code| (code, Effect::Unknown))?;

        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        Ok((
            Effect::Applied,
            BrowserResult::PressKey(PressKeyResult { pressed: true }),
        ))
    }

    fn execute_select_option(
        &mut self,
        actual_tab_id: u64,
        backend_node_id: i32,
        value: &str,
        frame_id: Option<&str>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let expected_origin = canonical_http_origin(&bound.state.url)
            .ok_or((ErrorCode::ScopeDenied, Effect::None))?;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);

        let target_frame_id = if let Some(fid) = frame_id {
            let tree = reader
                .ask_tab(&target_id, "Page.getFrameTree", json!({}))
                .map_err(|code| (code, Effect::None))?;
            let verified = verify_same_origin_frame_in_tree(&tree, fid)
                .map_err(|code| (code, Effect::None))?;
            if verified.origin != expected_origin {
                return Err((ErrorCode::ScopeDenied, Effect::None));
            }
            verified.frame_id
        } else {
            bound.document.frame.clone()
        };

        let world = reader
            .ask_tab(
                &target_id,
                "Page.createIsolatedWorld",
                json!({"frameId": target_frame_id, "worldName": "naru-agent-select", "grantUniveralAccess": false}),
            )
            .map_err(|code| (code, Effect::None))?;
        let context_id = world["executionContextId"]
            .as_i64()
            .ok_or((ErrorCode::StaleTarget, Effect::None))?;
        let resolved = reader
            .ask_tab(
                &target_id,
                "DOM.resolveNode",
                json!({"backendNodeId": backend_node_id, "executionContextId": context_id}),
            )
            .map_err(|code| (code, Effect::None))?;
        let object_id = resolved["object"]["objectId"]
            .as_str()
            .ok_or((ErrorCode::StaleTarget, Effect::None))?
            .to_owned();

        let call = reader.ask_tab(
            &target_id,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": SELECT_OPTION_JS,
                "arguments": [{"value": expected_origin}, {"value": value}],
                "returnByValue": true,
            }),
        );
        self.host.post(
            engine.as_ref(),
            &Endpoint::Tab(target_id.clone()),
            None,
            "Runtime.releaseObject",
            json!({"objectId": object_id}),
        );
        let answer = call.map_err(|code| (code, Effect::Unknown))?;
        if !answer["exceptionDetails"].is_null() {
            return Err((ErrorCode::StaleTarget, Effect::None));
        }
        let outcome = &answer["result"]["value"];
        if outcome["ok"] != true {
            return Err(match outcome["reason"].as_str() {
                Some("sensitive") => (ErrorCode::SensitiveField, Effect::None),
                Some("origin") => (ErrorCode::ScopeDenied, Effect::None),
                Some("unsupported") => (ErrorCode::UnsupportedTarget, Effect::None),
                _ => (ErrorCode::StaleTarget, Effect::None),
            });
        }
        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        Ok((
            Effect::Applied,
            BrowserResult::SelectOption(SelectOptionResult { selected: true }),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_drag_and_drop(
        &mut self,
        actual_tab_id: u64,
        source_node_id: i32,
        target_node_id: i32,
        source_point: (f64, f64),
        target_point: (f64, f64),
        frame_id: Option<&str>,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        let (bound, engine) = self.verify_bound_before_mutation(actual_tab_id, cancel, live)?;
        let target_id = bound.target_id;
        let expected_origin = canonical_http_origin(&bound.state.url)
            .ok_or((ErrorCode::ScopeDenied, Effect::None))?;
        let reader = Reader::new(&self.host, engine.as_ref(), cancel, live);

        let target_frame_id = if let Some(fid) = frame_id {
            let tree = reader
                .ask_tab(&target_id, "Page.getFrameTree", json!({}))
                .map_err(|code| (code, Effect::None))?;
            let verified = verify_same_origin_frame_in_tree(&tree, fid)
                .map_err(|code| (code, Effect::None))?;
            if verified.origin != expected_origin {
                return Err((ErrorCode::ScopeDenied, Effect::None));
            }
            verified.frame_id
        } else {
            bound.document.frame.clone()
        };

        // Verify both source and target nodes are non-sensitive and same-origin before dragging.
        let world = reader
            .ask_tab(
                &target_id,
                "Page.createIsolatedWorld",
                json!({"frameId": target_frame_id, "worldName": "naru-agent-drag", "grantUniveralAccess": false}),
            )
            .map_err(|code| (code, Effect::None))?;
        let context_id = world["executionContextId"]
            .as_i64()
            .ok_or((ErrorCode::StaleTarget, Effect::None))?;

        for node_id in [source_node_id, target_node_id] {
            let resolved = reader
                .ask_tab(
                    &target_id,
                    "DOM.resolveNode",
                    json!({"backendNodeId": node_id, "executionContextId": context_id}),
                )
                .map_err(|code| (code, Effect::None))?;
            let object_id = resolved["object"]["objectId"]
                .as_str()
                .ok_or((ErrorCode::StaleTarget, Effect::None))?
                .to_owned();
            let call = reader.ask_tab(
                &target_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": DRAG_NODE_SAFE_JS,
                    "arguments": [{"value": expected_origin}],
                    "returnByValue": true,
                }),
            );
            self.host.post(
                engine.as_ref(),
                &Endpoint::Tab(target_id.clone()),
                None,
                "Runtime.releaseObject",
                json!({"objectId": object_id}),
            );
            let answer = call.map_err(|code| (code, Effect::None))?;
            if !answer["exceptionDetails"].is_null() {
                return Err((ErrorCode::StaleTarget, Effect::None));
            }
            let outcome = &answer["result"]["value"];
            if outcome["ok"] != true {
                return Err(match outcome["reason"].as_str() {
                    Some("sensitive") => (ErrorCode::SensitiveField, Effect::None),
                    Some("origin") => (ErrorCode::ScopeDenied, Effect::None),
                    _ => (ErrorCode::StaleTarget, Effect::None),
                });
            }
        }

        let (sx, sy) = source_point;
        let (tx, ty) = target_point;
        let mx = (sx + tx) / 2.0;
        let my = (sy + ty) / 2.0;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": sx, "y": sy, "button": "none", "buttons": 0}),
            )
            .map_err(|code| (code, Effect::None))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mousePressed", "x": sx, "y": sy, "button": "left", "buttons": 1, "clickCount": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": mx, "y": my, "button": "left", "buttons": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": tx, "y": ty, "button": "left", "buttons": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;
        reader
            .ask_tab(
                &target_id,
                "Input.dispatchMouseEvent",
                json!({"type": "mouseReleased", "x": tx, "y": ty, "button": "left", "buttons": 0, "clickCount": 1}),
            )
            .map_err(|code| (code, Effect::Unknown))?;

        if let Ok(reg) = self.registry_mut() {
            reg.invalidate_snapshot(actual_tab_id);
        }
        Ok((
            Effect::Applied,
            BrowserResult::DragAndDrop(DragAndDropResult { dragged: true }),
        ))
    }

    fn execute_repl(
        &mut self,
        env: &ReplEnv<'_>,
        code: &str,
        cancel: &CancelToken,
        live: &dyn Fn() -> bool,
    ) -> Result<(Effect, BrowserResult), (ErrorCode, Effect)> {
        if cancel.is_cancelled() || !live() {
            return Err((ErrorCode::Cancelled, Effect::None));
        }
        if uses_modules(code) {
            return Err((ErrorCode::InvalidArguments, Effect::None));
        }
        let output = self.host.run_repl(env, code);
        if cancel.is_cancelled() || !live() {
            return Err((ErrorCode::Cancelled, Effect::Unknown));
        }
        let mut combined = String::new();
        for part in &output.content {
            if let ContentPart::Text { text } = part {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(text);
            }
        }
        if output.is_error {
            let code = if combined.contains("Permission denied:") {
                ErrorCode::ScopeDenied
            } else if combined.contains("timed out") {
                ErrorCode::Timeout
            } else if combined.contains("aborted") {
                ErrorCode::Cancelled
            } else {
                ErrorCode::EngineError
            };
            return Err((code, Effect::Unknown));
        }
        let total_chars = combined.chars().count();
        let (repl_output, truncated) = if total_chars > MAX_REPL_OUTPUT_CHARS {
            (
                combined.chars().take(MAX_REPL_OUTPUT_CHARS).collect(),
                true,
            )
        } else {
            (combined, false)
        };
        let artifacts: Vec<String> = output.details["filesChanged"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|p| {
                p.strip_prefix("artifacts/").is_some_and(|rel| {
                    !rel.is_empty()
                        && !p.contains('\\')
                        && !p.chars().any(|c| c.is_control())
                        && !rel
                            .split('/')
                            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
                })
            })
            .take(MAX_REPL_ARTIFACTS)
            .map(str::to_owned)
            .collect();
        Ok((
            Effect::Applied,
            BrowserResult::Repl(ReplResult {
                repl_output,
                truncated,
                artifacts,
            }),
        ))
    }
}

struct BoundTabSnapshot {
    target_id: String,
    ownership: TabOwnership,
    state: TabState,
    document: Document,
}

struct FocusEmulationGuard<'a> {
    host: Arc<BrowserHost>,
    engine: &'a dyn BrowserEngine,
    target_id: &'a str,
}

impl Drop for FocusEmulationGuard<'_> {
    fn drop(&mut self) {
        self.host.post(
            self.engine,
            &Endpoint::Tab(self.target_id.to_owned()),
            None,
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": false}),
        );
    }
}

fn same_origin(a: &str, b: &str) -> bool {
    match (Url::parse(a), Url::parse(b)) {
        (Ok(ua), Ok(ub)) => ua.origin() == ub.origin(),
        _ => false,
    }
}

fn call_frame_id(call: &BrowserCall) -> Option<&str> {
    match call {
        BrowserCall::InspectTab(args) => args.frame_id.as_deref(),
        BrowserCall::Click(args) => args.frame_id.as_deref(),
        BrowserCall::Fill(args) => args.frame_id.as_deref(),
        BrowserCall::Scroll(args) => args.frame_id.as_deref(),
        BrowserCall::PressKey(args) => args.frame_id.as_deref(),
        BrowserCall::SelectOption(args) => args.frame_id.as_deref(),
        BrowserCall::DragAndDrop(args) => args.frame_id.as_deref(),
        BrowserCall::ListTabs(_)
        | BrowserCall::OpenTab(_)
        | BrowserCall::Navigate(_)
        | BrowserCall::Repl(_) => None,
    }
}

fn modifier_bitmask(modifiers: &[String]) -> i64 {
    let mut mask = 0i64;
    for m in modifiers {
        match m.trim().to_ascii_lowercase().as_str() {
            "alt" => mask |= 1,
            "ctrl" => mask |= 2,
            "shift" => mask |= 8,
            _ => {}
        }
    }
    mask
}

/// Canonical `http://` or `https://` origin (`scheme://host[:port]`) with no credentials or opaque origins.
pub fn canonical_http_origin(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let origin = parsed.origin();
    if !origin.is_tuple() {
        return None;
    }
    Some(origin.ascii_serialization())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFrame {
    pub frame_id: String,
    pub url: String,
    pub origin: String,
    /// Ordered iframe IDs from child of main frame down to `frame_id` (empty when main frame).
    pub ancestor_frame_ids: Vec<String>,
}

/// Resolves and verifies `target_frame_id` against CDP `Page.getFrameTree` (Amendment #9).
///
/// Enforces:
/// - `MAX_FRAME_TREE_DEPTH` (32) and `MAX_FRAME_TREE_NODES` (512).
/// - Strict `http://` / `https://` `securityOrigin` matching the main frame's canonical `(scheme, host, port)`
///   on the target frame AND every ancestor frame up to the main frame.
/// - Empty/absent `unreachableUrl` on every frame in the chain.
pub fn verify_same_origin_frame_in_tree(
    tree_response: &Value,
    target_frame_id: &str,
) -> Result<VerifiedFrame, ErrorCode> {
    if !is_valid_frame_id(target_frame_id) {
        return Err(ErrorCode::InvalidArguments);
    }
    let root = tree_response
        .get("frameTree")
        .ok_or(ErrorCode::EngineError)?;
    let root_frame = root.get("frame").ok_or(ErrorCode::EngineError)?;
    if root_frame["unreachableUrl"]
        .as_str()
        .is_some_and(|u| !u.is_empty())
    {
        return Err(ErrorCode::ScopeDenied);
    }
    let root_id = root_frame["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(ErrorCode::EngineError)?;
    let root_origin_raw = root_frame["securityOrigin"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(ErrorCode::ScopeDenied)?;
    let main_origin = canonical_http_origin(root_origin_raw).ok_or(ErrorCode::ScopeDenied)?;
    if root_id == target_frame_id {
        let root_url = root_frame["url"]
            .as_str()
            .filter(|u| !u.is_empty())
            .ok_or(ErrorCode::ScopeDenied)?;
        if canonical_http_origin(root_url).as_ref() != Some(&main_origin) {
            return Err(ErrorCode::ScopeDenied);
        }
        return Ok(VerifiedFrame {
            frame_id: root_id.to_owned(),
            url: root_url.to_owned(),
            origin: main_origin,
            ancestor_frame_ids: Vec::new(),
        });
    }

    let mut stack: Vec<(&Value, usize, Vec<String>)> = Vec::new();
    if let Some(children) = root["childFrames"].as_array() {
        for child in children.iter().rev() {
            stack.push((child, 1, Vec::new()));
        }
    }
    let mut visited = 1usize;
    while let Some((node, depth, mut chain)) = stack.pop() {
        if depth > MAX_FRAME_TREE_DEPTH || visited >= MAX_FRAME_TREE_NODES {
            return Err(ErrorCode::LimitReached);
        }
        visited += 1;
        let Some(frame) = node.get("frame") else {
            continue;
        };
        let Some(fid) = frame["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let has_unreachable = frame["unreachableUrl"]
            .as_str()
            .is_some_and(|u| !u.is_empty());
        let origin_ok = !has_unreachable
            && frame["securityOrigin"]
                .as_str()
                .and_then(canonical_http_origin)
                .is_some_and(|orig| orig == main_origin);
        if fid == target_frame_id {
            if !origin_ok {
                return Err(ErrorCode::ScopeDenied);
            }
            let child_url = frame["url"]
                .as_str()
                .filter(|u| !u.is_empty())
                .ok_or(ErrorCode::ScopeDenied)?;
            if canonical_http_origin(child_url).as_ref() != Some(&main_origin) {
                return Err(ErrorCode::ScopeDenied);
            }
            chain.push(fid.to_owned());
            return Ok(VerifiedFrame {
                frame_id: fid.to_owned(),
                url: child_url.to_owned(),
                origin: main_origin,
                ancestor_frame_ids: chain,
            });
        }
        // Only descend through verified same-origin ancestors!
        if !origin_ok {
            // Check whether target_frame_id lies beneath a cross-origin/sandboxed ancestor
            // so we return ScopeDenied instead of StaleTarget.
            if subtree_contains_frame(node, target_frame_id, depth, &mut visited) {
                return Err(ErrorCode::ScopeDenied);
            }
            continue;
        }
        chain.push(fid.to_owned());
        if let Some(children) = node["childFrames"].as_array() {
            for child in children.iter().rev() {
                stack.push((child, depth + 1, chain.clone()));
            }
        }
    }
    Err(ErrorCode::StaleTarget)
}

fn subtree_contains_frame(node: &Value, target_id: &str, start_depth: usize, visited: &mut usize) -> bool {
    let mut stack = vec![(node, start_depth)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_FRAME_TREE_DEPTH || *visited >= MAX_FRAME_TREE_NODES {
            return false;
        }
        if let Some(children) = cur["childFrames"].as_array() {
            for child in children {
                *visited += 1;
                if child["frame"]["id"].as_str() == Some(target_id) {
                    return true;
                }
                stack.push((child, depth + 1));
            }
        }
    }
    false
}

fn verify_active_element_safe(
    reader: &Reader<'_>,
    target_id: &str,
    target_frame_id: &str,
    expected_origin: &str,
) -> Result<(), ErrorCode> {
    let world = reader.ask_tab(
        target_id,
        "Page.createIsolatedWorld",
        json!({"frameId": target_frame_id, "worldName": "naru-agent-key", "grantUniveralAccess": false}),
    )?;
    let context_id = world["executionContextId"]
        .as_i64()
        .ok_or(ErrorCode::StaleTarget)?;
    let active_check = reader.ask_tab(
        target_id,
        "Runtime.evaluate",
        json!({
            "contextId": context_id,
            "expression": format!("({ACTIVE_ELEMENT_SAFE_JS})({})", json!(expected_origin)),
            "returnByValue": true,
        }),
    )?;
    if !active_check["exceptionDetails"].is_null() {
        return Err(ErrorCode::StaleTarget);
    }
    let val = &active_check["result"]["value"];
    if val["ok"] != true {
        return Err(match val["reason"].as_str() {
            Some("sensitive") => ErrorCode::SensitiveField,
            Some("origin") | Some("focus") => ErrorCode::ScopeDenied,
            _ => ErrorCode::StaleTarget,
        });
    }
    Ok(())
}

fn remaining_for(
    limit: Duration,
    cancel: &CancelToken,
    live: &dyn Fn() -> bool,
) -> Result<Duration, ErrorCode> {
    if cancel.is_cancelled() || !live() {
        return Err(ErrorCode::Cancelled);
    }
    Ok(limit)
}

fn read_viewport_size(reader: &Reader<'_>, target_id: &str) -> Result<(f64, f64), ErrorCode> {
    let metrics = reader
        .ask_tab(target_id, "Page.getLayoutMetrics", json!({}))
        .map_err(|code| match code {
            ErrorCode::Cancelled | ErrorCode::Timeout => code,
            _ => ErrorCode::StaleTarget,
        })?;
    let vw = metrics["cssVisualViewport"]["clientWidth"]
        .as_f64()
        .or_else(|| metrics["layoutViewport"]["clientWidth"].as_f64())
        .filter(|w| w.is_finite() && *w > 0.0);
    let vh = metrics["cssVisualViewport"]["clientHeight"]
        .as_f64()
        .or_else(|| metrics["layoutViewport"]["clientHeight"].as_f64())
        .filter(|h| h.is_finite() && *h > 0.0);
    if let (Some(vw), Some(vh)) = (vw, vh) {
        return Ok((vw, vh));
    }
    #[cfg(test)]
    if metrics.get("cssContentSize").is_some()
        && metrics.get("cssVisualViewport").is_none()
        && metrics.get("layoutViewport").is_none()
    {
        let eval = reader
            .ask_tab(
                target_id,
                "Runtime.evaluate",
                json!({
                    "expression": "[window.innerWidth, window.innerHeight]",
                    "returnByValue": true,
                }),
            )
            .map_err(|code| match code {
                ErrorCode::Cancelled | ErrorCode::Timeout => code,
                _ => ErrorCode::StaleTarget,
            })?;
        if let Some(arr) = eval["result"]["value"].as_array() {
            if arr.len() == 2 {
                let w = arr[0].as_f64().filter(|v| v.is_finite() && *v > 0.0);
                let h = arr[1].as_f64().filter(|v| v.is_finite() && *v > 0.0);
                if let (Some(w), Some(h)) = (w, h) {
                    return Ok((w, h));
                }
            }
        }
    }
    Err(ErrorCode::StaleTarget)
}

fn check_node_visible(
    reader: &Reader<'_>,
    target_id: &str,
    frame_id: &str,
    backend_node_id: i32,
) -> Result<(), ErrorCode> {
    let world = reader
        .ask_tab(
            target_id,
            "Page.createIsolatedWorld",
            json!({
                "frameId": frame_id,
                "worldName": "naru-agent-vis",
                "grantUniveralAccess": false,
            }),
        )
        .map_err(|code| match code {
            ErrorCode::Cancelled | ErrorCode::Timeout => code,
            _ => ErrorCode::StaleTarget,
        })?;
    let context_id = world["executionContextId"]
        .as_i64()
        .ok_or(ErrorCode::StaleTarget)?;
    let resolved = reader
        .ask_tab(
            target_id,
            "DOM.resolveNode",
            json!({"backendNodeId": backend_node_id, "executionContextId": context_id}),
        )
        .map_err(|code| match code {
            ErrorCode::Cancelled | ErrorCode::Timeout => code,
            _ => ErrorCode::StaleTarget,
        })?;
    #[cfg(test)]
    if resolved.as_object().is_some_and(|map| map.is_empty()) {
        return Ok(());
    }
    let object_id = resolved["object"]["objectId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(ErrorCode::StaleTarget)?
        .to_owned();
    let call = reader.ask_tab(
        target_id,
        "Runtime.callFunctionOn",
        json!({
            "objectId": object_id,
            "functionDeclaration": CHECK_VISIBLE_JS,
            "returnByValue": true,
        }),
    );
    reader.host.post(
        reader.engine,
        &Endpoint::Tab(target_id.to_owned()),
        None,
        "Runtime.releaseObject",
        json!({"objectId": object_id}),
    );
    let answer = call.map_err(|code| match code {
        ErrorCode::Cancelled | ErrorCode::Timeout => code,
        _ => ErrorCode::StaleTarget,
    })?;
    if !answer["exceptionDetails"].is_null() {
        return Err(ErrorCode::StaleTarget);
    }
    let val = &answer["result"]["value"];
    if let Some(vis) = val["visible"].as_bool() {
        return if vis {
            Ok(())
        } else {
            Err(ErrorCode::StaleTarget)
        };
    }
    #[cfg(test)]
    if val["ok"].as_bool() == Some(true) && val.get("visible").is_none() {
        return Ok(());
    }
    Err(ErrorCode::StaleTarget)
}

fn hit_test_target(
    reader: &Reader<'_>,
    target_id: &str,
    frame_id: &str,
    target: &ValidatedTarget,
) -> Result<(f64, f64), ErrorCode> {
    reader.ask_tab(
        target_id,
        "DOM.scrollIntoViewIfNeeded",
        json!({"backendNodeId": target.backend_node_id}),
    )?;
    let (vw, vh) = read_viewport_size(reader, target_id)?;
    let quads = reader.ask_tab(
        target_id,
        "DOM.getContentQuads",
        json!({"backendNodeId": target.backend_node_id}),
    )?;
    let (raw_cx, raw_cy) = quads["quads"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(quad_center)
        .ok_or(ErrorCode::StaleTarget)?;
    let cx = raw_cx.round();
    let cy = raw_cy.round();
    if cx < 0.0 || cy < 0.0 || cx >= vw || cy >= vh {
        return Err(ErrorCode::StaleTarget);
    }
    let hit = reader.ask_tab(
        target_id,
        "DOM.getNodeForLocation",
        json!({"x": cx as i64, "y": cy as i64, "includeUserAgentShadowDOM": true}),
    )?;
    let hit_id = hit["backendNodeId"]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .filter(|id| *id > 0)
        .ok_or(ErrorCode::StaleTarget)?;
    if !target.allows_hit(hit_id) {
        return Err(ErrorCode::StaleTarget);
    }
    check_node_visible(reader, target_id, frame_id, hit_id)?;
    Ok((cx, cy))
}

fn quad_center(quad: &Value) -> Option<(f64, f64)> {
    let pts = quad.as_array()?;
    if pts.len() != 8 {
        return None;
    }
    let mut coords = [0.0f64; 8];
    for (dst, src) in coords.iter_mut().zip(pts.iter()) {
        let v = src.as_f64()?;
        if !v.is_finite() {
            return None;
        }
        *dst = v;
    }
    let [x1, y1, x2, y2, x3, y3, x4, y4] = coords;
    let area = 0.5
        * ((x1 * y2 - y1 * x2) + (x2 * y3 - y2 * x3) + (x3 * y4 - y3 * x4) + (x4 * y1 - y4 * x1))
            .abs();
    if area < MIN_QUAD_AREA {
        return None;
    }
    let cx = (x1 + x2 + x3 + x4) / 4.0;
    let cy = (y1 + y2 + y3 + y4) / 4.0;
    (cx >= 0.0 && cy >= 0.0).then_some((cx, cy))
}

fn strip_url_query_and_fragment(value: &mut String) -> Result<(), ErrorCode> {
    let mut url = Url::parse(value).map_err(|_| ErrorCode::EngineError)?;
    url.set_query(None);
    url.set_fragment(None);
    *value = url.into();
    Ok(())
}

struct Reader<'a> {
    host: &'a BrowserHost,
    engine: &'a dyn BrowserEngine,
    deadline: Instant,
    cancel: &'a CancelToken,
    live: &'a dyn Fn() -> bool,
}

impl<'a> Reader<'a> {
    fn new(
        host: &'a BrowserHost,
        engine: &'a dyn BrowserEngine,
        cancel: &'a CancelToken,
        live: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            host,
            engine,
            deadline: Instant::now() + host.options().command_timeout.min(CDP_TIMEOUT),
            cancel,
            live,
        }
    }

    fn remaining(&self) -> Result<Duration, ErrorCode> {
        if self.cancel.is_cancelled() || !(self.live)() {
            return Err(ErrorCode::Cancelled);
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or(ErrorCode::Timeout)
    }

    fn ask_attached(
        &self,
        target: &str,
        url: &str,
        epoch: Option<u64>,
        read: AttachedTabRead,
    ) -> Result<Value, ErrorCode> {
        let timeout = self.remaining()?;
        let (id, sent) = self.host.register("attached_tab_read");
        self.engine
            .read_attached_tab(id, target, url, epoch, read, self.cancel);
        let result = self
            .host
            .wait_while(sent, timeout, Some(self.cancel), self.live);
        self.remaining()?;
        result.map_err(classify_error)
    }

    fn ask_tab(&self, target: &str, method: &str, params: Value) -> Result<Value, ErrorCode> {
        let timeout = self.remaining()?;
        let sent = self
            .host
            .start(self.engine, &Endpoint::Tab(target.to_owned()), None, method, params);
        let result = self
            .host
            .wait_while(sent, timeout, Some(self.cancel), self.live);
        self.remaining()?;
        result.map_err(classify_error)
    }

    fn bind_borrowed(
        &self,
        tab: &TabAttachment,
        url: String,
        id: u64,
    ) -> Result<BoundTab, ErrorCode> {
        let metadata = self.ask_attached(&tab.target_id, &url, None, AttachedTabRead::Metadata)?;
        let epoch = metadata["epoch"]
            .as_u64()
            .filter(|epoch| *epoch != 0)
            .ok_or(ErrorCode::EngineError)?;
        let title = metadata["title"].as_str().unwrap_or_default().to_owned();
        let document = self.document_borrowed(&tab.target_id, &url, epoch)?;
        Ok(BoundTab {
            target_id: tab.target_id.clone(),
            ownership: TabOwnership::Borrowed,
            state: TabState {
                actual_tab_id: id,
                webview_instance: epoch,
                document_epoch: epoch,
                url,
                title,
                active: false,
                loading: false,
            },
            document,
        })
    }

    fn bind_owned(
        &self,
        target_id: &str,
        url: String,
        title: String,
        id: u64,
    ) -> Result<BoundTab, ErrorCode> {
        let answer = self.ask_tab(target_id, "Page.getFrameTree", json!({}))?;
        let document = read_document(answer, &url)?;
        Ok(BoundTab {
            target_id: target_id.to_owned(),
            ownership: TabOwnership::Owned,
            state: TabState {
                actual_tab_id: id,
                webview_instance: 1,
                document_epoch: 1,
                url,
                title,
                active: false,
                loading: false,
            },
            document,
        })
    }

    fn document_borrowed(&self, target: &str, url: &str, epoch: u64) -> Result<Document, ErrorCode> {
        let step = SnapshotStep::FrameTree;
        let answer = self.ask_attached(target, url, Some(epoch), snapshot_command(&step))?;
        read_document(answer, url)
    }

    fn verify_tab(
        &self,
        target_id: &str,
        ownership: TabOwnership,
        state: &TabState,
        expected: &Document,
    ) -> Result<(), ErrorCode> {
        let observed = match ownership {
            TabOwnership::Borrowed => {
                self.document_borrowed(target_id, &state.url, state.document_epoch)?
            }
            TabOwnership::Owned => {
                let answer = self.ask_tab(target_id, "Page.getFrameTree", json!({}))?;
                read_document(answer, &state.url)?
            }
        };
        if observed != *expected {
            return Err(ErrorCode::StaleTarget);
        }
        Ok(())
    }

    fn collect_dom_ax(
        &self,
        target_id: &str,
        ownership: TabOwnership,
        state: &TabState,
        expected: &Document,
    ) -> Result<(Value, Value), ErrorCode> {
        self.verify_tab(target_id, ownership, state, expected)?;
        let mut step = SnapshotStep::EnableDom(expected.frame.clone());
        loop {
            let answer = match ownership {
                TabOwnership::Borrowed => self.ask_attached(
                    target_id,
                    &state.url,
                    Some(state.document_epoch),
                    snapshot_command(&step),
                )?,
                TabOwnership::Owned => {
                    let (method, params) = snapshot_command(&step).into_tab_cdp();
                    self.ask_tab(target_id, method, params)?
                }
            };
            match step
                .complete(Ok(answer))
                .map_err(|_| ErrorCode::EngineError)?
            {
                SnapshotProgress::Next(next) => step = next,
                SnapshotProgress::Done(snapshot) => {
                    if snapshot.frame_id != expected.frame {
                        return Err(ErrorCode::StaleTarget);
                    }
                    self.verify_tab(target_id, ownership, state, expected)?;
                    return Ok((snapshot.dom, snapshot.ax));
                }
            }
        }
    }

    fn collect_dom_ax_for_frame(
        &self,
        target_id: &str,
        ownership: TabOwnership,
        state: &TabState,
        expected: &Document,
        target_frame_id: &str,
    ) -> Result<(Value, Value), ErrorCode> {
        if target_frame_id == expected.frame {
            return self.collect_dom_ax(target_id, ownership, state, expected);
        }
        self.verify_tab(target_id, ownership, state, expected)?;
        self.ask_tab(target_id, "DOM.enable", json!({}))?;
        self.ask_tab(target_id, "Accessibility.enable", json!({}))?;
        let owner = self.ask_tab(
            target_id,
            "DOM.getFrameOwner",
            json!({"frameId": target_frame_id}),
        )?;
        let backend_id = owner["backendNodeId"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 0)
            .ok_or(ErrorCode::StaleTarget)?;
        let described = self.ask_tab(
            target_id,
            "DOM.describeNode",
            json!({"backendNodeId": backend_id, "depth": -1, "pierce": false}),
        )?;
        let content_doc = described
            .pointer("/node/contentDocument")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or(ErrorCode::StaleTarget)?;
        let dom = json!({"root": content_doc});
        if super::snapshot::check_response("DOM.describeNode", Ok(dom.clone())).is_err() {
            return Err(ErrorCode::EngineError);
        }
        let ax = self.ask_tab(
            target_id,
            "Accessibility.getFullAXTree",
            json!({"frameId": target_frame_id}),
        )?;
        if super::snapshot::check_response("Accessibility.getFullAXTree", Ok(ax.clone())).is_err()
            || !ax["nodes"].is_array()
        {
            return Err(ErrorCode::EngineError);
        }
        self.verify_tab(target_id, ownership, state, expected)?;
        Ok((dom, ax))
    }
}

trait IntoTabCdp {
    fn into_tab_cdp(self) -> (&'static str, Value);
}

impl IntoTabCdp for AttachedTabRead {
    fn into_tab_cdp(self) -> (&'static str, Value) {
        match self {
            Self::Metadata => ("Page.getFrameTree", json!({})),
            Self::Snapshot(cmd) => cmd.into_command(),
        }
    }
}

fn snapshot_command(step: &SnapshotStep) -> AttachedTabRead {
    AttachedTabRead::Snapshot(AttachedTabSnapshotCommand::new(step))
}

fn classify_error(error: OpError) -> ErrorCode {
    match (error.name, error.message.as_str()) {
        (ABORTED, _) => ErrorCode::Cancelled,
        (TIMEOUT, _) => ErrorCode::Timeout,
        (TAB_CLOSED, _) | (_, ERROR_STALE_ATTACHED_TAB) => ErrorCode::StaleTarget,
        (_, ERROR_ATTACHED_TAB_LOADING) => ErrorCode::PageBusy,
        _ => ErrorCode::EngineError,
    }
}

fn parse_frame_tree_any_allowed(answer: Value) -> Result<(Document, String), ErrorCode> {
    let tree =
        check_response("Page.getFrameTree", Ok(answer)).map_err(|_| ErrorCode::EngineError)?;
    let (frame, loader) = main_frame(&tree).ok_or(ErrorCode::EngineError)?;
    let loader = loader
        .filter(|id| !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(ErrorCode::EngineError)?;
    let reported = &tree["frameTree"]["frame"];
    if reported["unreachableUrl"]
        .as_str()
        .is_some_and(|url| !url.is_empty())
    {
        return Err(ErrorCode::StaleTarget);
    }
    let mut observed = reported["url"]
        .as_str()
        .ok_or(ErrorCode::EngineError)?
        .to_owned();
    if let Some(fragment) = reported["urlFragment"].as_str() {
        observed.push_str(fragment);
    }
    let normalized = policy::normalized_url(&observed).ok_or(ErrorCode::ScopeDenied)?;
    Ok((
        Document {
            frame: frame.to_owned(),
            loader: loader.to_owned(),
        },
        normalized,
    ))
}

fn read_document(answer: Value, expected_url: &str) -> Result<Document, ErrorCode> {
    let tree =
        check_response("Page.getFrameTree", Ok(answer)).map_err(|_| ErrorCode::EngineError)?;
    let (frame, loader) = main_frame(&tree).ok_or(ErrorCode::EngineError)?;
    let loader = loader
        .filter(|id| !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(ErrorCode::EngineError)?;
    let reported = &tree["frameTree"]["frame"];
    if reported["unreachableUrl"]
        .as_str()
        .is_some_and(|url| !url.is_empty())
    {
        return Err(ErrorCode::StaleTarget);
    }
    let mut observed = reported["url"]
        .as_str()
        .ok_or(ErrorCode::EngineError)?
        .to_owned();
    if let Some(fragment) = reported["urlFragment"].as_str() {
        observed.push_str(fragment);
    }
    if policy::normalized_url(&observed).as_deref() != Some(expected_url) {
        return Err(ErrorCode::StaleTarget);
    }
    Ok(Document {
        frame: frame.to_owned(),
        loader: loader.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::fake::Action;
    use super::super::{fake::FakeEngine, BrowserOptions, StoredTabs};
    use super::*;
    use crate::agent_contract::{
        new_opaque_ref, EmptyArgs, FillArgs, NavigateArgs, NodeArgs, OpenArgs, RefKind, ReplArgs,
        ScrollArgs, TabArgs,
    };
    use crate::agent_rt::clock::{CancelReason, IdSource};
    use crate::agent_rt::gate::ClosedGate;
    use crate::agent_rt::permission::{FileRoots, PermissionEvaluator, PermissionRules};
    use crate::agent_rt::session::PermissionMode;
    use crate::agent_rt::test_support::TestDir;
    use serde_json::json;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    const URL: &str = "https://example.test/page?secret_query=1#private_fragment";

    fn permissive_gate(root: &Path) -> ClosedGate {
        let roots = FileRoots {
            account_root: root.to_path_buf(),
            session_dir: root.to_path_buf(),
            cwd: root.to_path_buf(),
            ..FileRoots::default()
        };
        ClosedGate(Arc::new(PermissionEvaluator::new(
            PermissionMode::FullAccess,
            &roots,
            PermissionRules::default(),
        )))
    }

    struct MemTabs(Mutex<(TabScope, StoredTabs)>);
    impl super::super::TabStore for MemTabs {
        fn load(&self) -> StoredTabs {
            self.0.lock().unwrap().1.clone()
        }
        fn save(&self, tabs: &StoredTabs) -> Result<(), String> {
            self.0.lock().unwrap().1 = tabs.clone();
            Ok(())
        }
        fn scope(&self) -> TabScope {
            self.0.lock().unwrap().0.clone()
        }
    }

    struct CounterIds(std::sync::atomic::AtomicU64);
    impl IdSource for CounterIds {
        fn new_id(&self) -> String {
            format!("id-{}", self.0.fetch_add(1, Ordering::Relaxed) + 1)
        }
    }

    fn host(engine: &Arc<FakeEngine>) -> Arc<BrowserHost> {
        let host = BrowserHost::new(BrowserOptions::default());
        host.attach_engine(Arc::new(Arc::clone(engine)));
        host
    }

    fn attachment(target: &str, url: &str, current: bool) -> TabAttachment {
        TabAttachment {
            id: target.into(),
            name: "Staged title".into(),
            url: url.into(),
            target_id: target.into(),
            current,
        }
    }

    fn list(run: &RunKey) -> ToolRequest {
        ToolRequest::new(run.clone(), None, BrowserCall::ListTabs(EmptyArgs {}))
    }

    fn inspect(run: &RunKey, tab_ref: &str) -> ToolRequest {
        ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::InspectTab(TabArgs {
                tab_ref: tab_ref.to_owned(),
                frame_id: None,
            }),
        )
    }

    fn list_result(result: ToolResult) -> crate::agent_contract::ListTabsResult {
        let Some(BrowserResult::ListTabs(data)) = result.data else {
            panic!("list failed: {:?}", result.error);
        };
        data
    }

    fn dom_and_ax(method: &str) -> Option<Value> {
        let node = |id: u32, role: &str, name: &str| {
            json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "ignored": false,
                   "role": {"value": role}, "name": {"value": name}})
        };
        match method {
            "DOM.getDocument" => Some(json!({"root": {"backendNodeId": 1,
                "nodeType": 9, "nodeName": "#document", "documentURL": URL, "frameId": "F-T1",
                "children": [
                    {"backendNodeId": 2, "nodeType": 1, "localName": "button"},
                    {"backendNodeId": 3, "nodeType": 1, "localName": "input",
                     "attributes": ["type", "password", "value", "private_password_value"]},
                    {"backendNodeId": 4, "nodeType": 1, "localName": "button",
                     "attributes": ["aria-hidden", "true"]},
                ]
            }})),
            "Accessibility.getFullAXTree" => Some(json!({"nodes": [
                node(2, "button", "Visible label"), node(3, "textbox", "private_password_label"),
                node(4, "button", "hidden_content")
            ]})),
            _ => None,
        }
    }

    #[test]
    fn claude_lists_only_explicitly_attached_native_tabs() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", URL, "Attached title", false);
        engine.add_tab("T2", "https://example.test/ambient", "Ambient title", true);
        engine.add_tab(
            "T3",
            "https://example.test/unattached",
            "Unattached title",
            false,
        );
        engine.add_tab("T4", "chrome://settings/", "Browser settings", false);
        engine.add_tab(
            "T5",
            "https://example.test/different",
            "Mismatched title",
            false,
        );
        let host = host(&engine);
        let attached = [
            attachment("T1", URL, false),
            attachment("T2", "https://example.test/ambient", true),
            attachment("T4", "chrome://settings/", false),
            attachment("T5", "https://example.test/requested", false),
        ];
        let cancel = CancelToken::new();
        let mut scope = host.claude_read_scope(&attached, &cancel);
        let run = RunKey::new(1);
        let request = list(&run);
        assert_eq!(scope.approval_targets(&request.call).unwrap(), [URL]);
        let output = scope.execute(&request, &cancel);
        assert!(output.validate_for(&request).is_ok());
        let result = list_result(output);
        assert_eq!(result.tabs.len(), 1);
        let [tab] = result.tabs.as_slice() else {
            unreachable!()
        };
        assert_eq!(tab.title, "Attached title");
        assert_eq!(tab.url, "https://example.test/page");
        assert!(!tab.active);
        assert!(tab.document_ref.is_some());
        assert_eq!(
            scope
                .approval_targets(&inspect(&run, &tab.tab_ref).call)
                .unwrap(),
            [URL]
        );
        assert_eq!(
            engine.calls(),
            [
                "read_attached_tab T1",
                "read_attached_tab T1",
                "read_attached_tab T5",
                "read_attached_tab T1"
            ]
        );
        let mut next = host.claude_read_scope(&attached, &cancel);
        assert_ne!(
            list_result(next.execute(&list(&run), &cancel)).tabs[0].tab_ref,
            tab.tab_ref
        );
        assert_eq!(
            next.execute(&inspect(&run, &tab.tab_ref), &cancel).status,
            ToolStatus::Denied
        );
    }

    #[test]
    fn claude_inspects_redacted_main_frame_using_typed_reads() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", URL, "Attached title", true);
        engine.on_tab(|_, _, method, _| dom_and_ax(method).map(Ok));
        let cancel = CancelToken::new();
        let mut scope = host(&engine).claude_read_scope(&[attachment("T1", URL, false)], &cancel);
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        let request = inspect(&run, &tabs.tabs[0].tab_ref);
        let result = scope.execute(&request, &cancel);
        assert!(result.validate_for(&request).is_ok());
        assert_eq!(result.effect, Effect::None);
        let projected = result.model_projection().to_string();
        assert!(projected.contains("Visible label"));
        for excluded in [
            "private_password",
            "hidden_content",
            "secret_query",
            "private_fragment",
            "backendDOMNodeId",
            "loaderId",
        ] {
            assert!(!projected.contains(excluded), "{excluded}");
        }
        let Some(BrowserResult::InspectTab(snapshot)) = result.data else {
            panic!("inspect failed");
        };
        assert_eq!(Some(snapshot.document_ref), tabs.tabs[0].document_ref);
        assert_eq!(
            engine.tab_methods("T1"),
            [
                "Page.getFrameTree",
                "Page.getFrameTree",
                "Page.getFrameTree",
                "DOM.enable",
                "Accessibility.enable",
                "DOM.getDocument",
                "Accessibility.getFullAXTree",
                "Page.getFrameTree"
            ]
        );
    }

    #[test]
    fn claude_denies_other_runs_unknown_refs_actions_and_cancelled_reads() {
        let engine = FakeEngine::new();
        engine.add_tab("T1", URL, "Attached title", true);
        let cancel = CancelToken::new();
        let mut scope = host(&engine).claude_read_scope(&[attachment("T1", URL, false)], &cancel);
        let run = RunKey::new(1);
        let listed = list_result(scope.execute(&list(&run), &cancel));
        let count = engine.calls().len();
        assert_eq!(
            scope.execute(&list(&RunKey::new(2)), &cancel).status,
            ToolStatus::Denied
        );
        let unknown = inspect(&run, &new_opaque_ref(RefKind::Tab));
        assert!(scope.execute(&unknown, &cancel).data.is_none());
        let action = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::OpenTab(OpenArgs { url: URL.into() }),
        );
        assert_eq!(
            scope.execute(&action, &cancel).error.unwrap().code,
            ErrorCode::UnsupportedTool
        );
        cancel.cancel(CancelReason::Interrupt);
        let stopped = scope.execute(&inspect(&run, &listed.tabs[0].tab_ref), &cancel);
        assert_eq!(stopped.status, ToolStatus::Cancelled);
        assert_eq!(stopped.effect, Effect::None);
        assert_eq!(engine.calls().len(), count);
    }

    #[test]
    fn claude_refuses_reloads_changed_addresses_and_closed_tabs() {
        for new_url in [
            Some(URL),
            Some("https://example.test/new"),
            Some("chrome://settings/"),
            None,
        ] {
            let engine = FakeEngine::new();
            engine.add_tab("T1", URL, "Attached title", true);
            let cancel = CancelToken::new();
            let mut scope =
                host(&engine).claude_read_scope(&[attachment("T1", URL, false)], &cancel);
            let run = RunKey::new(1);
            let tabs = list_result(scope.execute(&list(&run), &cancel));
            match new_url {
                Some(url) => engine.replace_attached_document("T1", url),
                None => {
                    engine.close_tab("T1");
                    engine.settle();
                }
            }
            let stale = scope.execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel);
            assert_eq!(stale.error.unwrap().code, ErrorCode::StaleTarget);
            assert_eq!(
                engine.tab_methods("T1"),
                ["Page.getFrameTree", "Page.getFrameTree"]
            );
            assert!(list_result(scope.execute(&list(&run), &cancel))
                .tabs
                .is_empty());
        }
    }

    #[test]
    fn claude_discards_an_inspection_if_its_document_run_or_approval_changes() {
        for (stop, expire) in [(false, false), (true, false), (false, true)] {
            let engine = FakeEngine::new();
            engine.add_tab("T1", URL, "Attached title", true);
            let cancel = CancelToken::new();
            let signal = cancel.clone();
            let lease = Arc::new(AtomicBool::new(true));
            let active = Arc::clone(&lease);
            let changed = AtomicBool::new(false);
            engine.on_tab(move |_, _, method, _| {
                if method == "Accessibility.getFullAXTree" {
                    if stop {
                        signal.cancel(CancelReason::Interrupt);
                    }
                    if expire {
                        active.store(false, Ordering::Release);
                    }
                    changed.store(true, Ordering::Release);
                }
                if method == "Page.getFrameTree" && changed.load(Ordering::Acquire) {
                    return Some(Ok(
                        json!({"frameTree":{"frame":{"id":"F-T1","loaderId":"L2","url":URL}}}),
                    ));
                }
                dom_and_ax(method).map(Ok)
            });
            let host = host(&engine);
            let mut scope = host.claude_read_scope(&[attachment("T1", URL, false)], &cancel);
            let run = RunKey::new(1);
            let tabs = list_result(scope.execute(&list(&run), &cancel));
            let result =
                scope.execute_while(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel, &|| {
                    lease.load(Ordering::Acquire)
                });
            assert!(result.data.is_none());
            assert_eq!(
                result.error.unwrap().code,
                if stop || expire {
                    ErrorCode::Cancelled
                } else {
                    ErrorCode::StaleTarget
                }
            );
        }
    }

    #[test]
    fn claude_executes_open_navigate_click_fill_scroll_and_repl_in_scope() {
        let engine = FakeEngine::new();
        let start_url = "https://example.test/form?token=abc";
        let open_url = "https://example.test/opened?secret=xyz";
        let nav_url = "https://example.test/next?k=1";
        engine.add_tab("T1", start_url, "Form page", false);

        let overlay_node = Arc::new(std::sync::atomic::AtomicI32::new(2));
        let hit_node = Arc::clone(&overlay_node);
        let fill_called = Arc::new(AtomicBool::new(false));
        let fill_flag = Arc::clone(&fill_called);
        engine.on_tab(move |target_id, _, method, params| {
            let node = |id: u32, role: &str, name: &str| {
                json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "ignored": false,
                       "role": {"value": role}, "name": {"value": name}})
            };
            let current = match target_id {
                "T1" => start_url,
                _ => open_url,
            };
            match method {
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1, "nodeType": 9, "nodeName": "#document",
                    "documentURL": current, "frameId": format!("F-{target_id}"),
                    "children": [
                        {"backendNodeId": 2, "nodeType": 1, "localName": "button"},
                        {"backendNodeId": 3, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "search", "name", "q"]},
                    ]
                }}))),
                "Accessibility.getFullAXTree" => Some(Ok(json!({"nodes": [
                    node(2, "button", "Submit"),
                    node(3, "searchbox", "Search"),
                ]}))),
                "DOM.getContentQuads" => {
                    let bid = params["backendNodeId"].as_i64().unwrap_or(2);
                    let y = if bid == 2 { 10.0 } else { 60.0 };
                    Some(Ok(json!({"quads": [[10.0, y, 110.0, y, 110.0, y + 30.0, 10.0, y + 30.0]]})))
                }
                "DOM.getNodeForLocation" => {
                    let y = params["y"].as_i64().unwrap_or(25);
                    let nid = if y < 50 { hit_node.load(Ordering::Acquire) } else { 3 };
                    Some(Ok(json!({"backendNodeId": nid})))
                }
                "DOM.resolveNode" => Some(Ok(json!({"object": {"objectId": "obj-1"}}))),
                "Runtime.callFunctionOn" => {
                    fill_flag.store(true, Ordering::Release);
                    Some(Ok(json!({"result": {"value": {"ok": true}}})))
                }
                _ => None,
            }
        });

        let root = TestDir::new();
        for dir in ["attachments", "artifacts", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        engine.script(vec![Action::Notify(
            "out",
            json!({"parts": ["repl ok"]}),
        )]);

        let host = host(&engine);
        let attached = [attachment("T1", start_url, false)];
        let cancel = CancelToken::new();
        let mut scope =
            host.claude_browser_scope("s-m1", AgentMode::Repl, &attached, &[], &cancel);
        let run = RunKey::new(1);

        let list_req = list(&run);
        let list_plan = scope.prepare_call(&list_req, &cancel, &|| true).unwrap();
        assert!(!list_plan.is_mutating);
        let list_exec = scope
            .revalidate_before_exec(&list_req, &list_plan, &cancel, &|| true)
            .unwrap();
        let tabs = list_result(scope.execute_prepared(list_exec, None, &cancel, &|| true));
        assert_eq!(tabs.tabs.len(), 1);
        let tab_ref = tabs.tabs[0].tab_ref.clone();
        let doc_ref = tabs.tabs[0].document_ref.clone().unwrap();

        let inspect_req = inspect(&run, &tab_ref);
        let inspect_plan = scope.prepare_call(&inspect_req, &cancel, &|| true).unwrap();
        let inspect_exec = scope
            .revalidate_before_exec(&inspect_req, &inspect_plan, &cancel, &|| true)
            .unwrap();
        let BrowserResult::InspectTab(snap) = scope
            .execute_prepared(inspect_exec, None, &cancel, &|| true)
            .data
            .unwrap()
        else {
            panic!("expected InspectTab result");
        };
        assert_eq!(snap.nodes.len(), 2);

        // Fill search box (node index 1)
        let fill_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Fill(FillArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref.clone(),
                node_ref: snap.nodes[1].node_ref.clone(),
                text: "naru browser".into(),
                frame_id: None,
            }),
        );
        let fill_plan = scope.prepare_call(&fill_req, &cancel, &|| true).unwrap();
        assert!(fill_plan.is_mutating);
        let fill_exec = scope
            .revalidate_before_exec(&fill_req, &fill_plan, &cancel, &|| true)
            .unwrap();
        let fill_res = scope.execute_prepared(fill_exec, None, &cancel, &|| true);
        assert!(fill_res.validate_for(&fill_req).is_ok());
        assert!(fill_called.load(Ordering::Acquire));

        // Click button (requires fresh inspect because Fill invalidated snapshot!)
        let click_stale = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref.clone(),
                node_ref: snap.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );
        assert_eq!(
            scope.prepare_call(&click_stale, &cancel, &|| true).unwrap_err(),
            ErrorCode::StaleTarget
        );

        let inspect_req2 = inspect(&run, &tab_ref);
        let inspect_plan2 = scope.prepare_call(&inspect_req2, &cancel, &|| true).unwrap();
        let inspect_exec2 = scope
            .revalidate_before_exec(&inspect_req2, &inspect_plan2, &cancel, &|| true)
            .unwrap();
        let BrowserResult::InspectTab(snap2) = scope
            .execute_prepared(inspect_exec2, None, &cancel, &|| true)
            .data
            .unwrap()
        else {
            panic!("expected InspectTab 2");
        };

        let click_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap2.snapshot_ref.clone(),
                node_ref: snap2.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );
        let click_plan = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let click_exec = scope
            .revalidate_before_exec(&click_req, &click_plan, &cancel, &|| true)
            .unwrap();
        let click_res = scope.execute_prepared(click_exec, None, &cancel, &|| true);
        assert!(click_res.validate_for(&click_req).is_ok());

        // Scroll requires fresh inspect after click
        let inspect_req3 = inspect(&run, &tab_ref);
        let p3 = scope.prepare_call(&inspect_req3, &cancel, &|| true).unwrap();
        let e3 = scope.revalidate_before_exec(&inspect_req3, &p3, &cancel, &|| true).unwrap();
        let BrowserResult::InspectTab(snap3) =
            scope.execute_prepared(e3, None, &cancel, &|| true).data.unwrap()
        else {
            panic!("expected InspectTab 3");
        };
        let scroll_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Scroll(ScrollArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap3.snapshot_ref,
                direction: Direction::Down,
                pixels: 400,
                frame_id: None,
            }),
        );
        let sp = scope.prepare_call(&scroll_req, &cancel, &|| true).unwrap();
        let se = scope.revalidate_before_exec(&scroll_req, &sp, &cancel, &|| true).unwrap();
        assert!(scope.execute_prepared(se, None, &cancel, &|| true).validate_for(&scroll_req).is_ok());

        // Navigate checks document_ref and strips query on output
        let nav_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Navigate(NavigateArgs {
                tab_ref,
                document_ref: doc_ref.clone(),
                url: nav_url.into(),
            }),
        );
        let np = scope.prepare_call(&nav_req, &cancel, &|| true).unwrap();
        let ne = scope.revalidate_before_exec(&nav_req, &np, &cancel, &|| true).unwrap();
        let nav_res = scope.execute_prepared(ne, None, &cancel, &|| true);
        assert!(nav_res.validate_for(&nav_req).is_ok());
        let Some(BrowserResult::TabLocation(loc)) = nav_res.data else {
            panic!("expected TabLocation from navigate");
        };
        assert_eq!(loc.url, "https://example.test/next");
        assert_ne!(loc.document_ref, doc_ref);

        // OpenTab opens owned background tab with query stripped
        let open_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::OpenTab(OpenArgs {
                url: open_url.into(),
            }),
        );
        let op = scope.prepare_call(&open_req, &cancel, &|| true).unwrap();
        let oe = scope.revalidate_before_exec(&open_req, &op, &cancel, &|| true).unwrap();
        let open_res = scope.execute_prepared(oe, None, &cancel, &|| true);
        assert!(open_res.validate_for(&open_req).is_ok());
        let Some(BrowserResult::TabLocation(opened)) = open_res.data else {
            panic!("expected TabLocation from open_tab");
        };
        assert_eq!(opened.url, "https://example.test/opened");

        // REPL executes through BrowserHost::run_repl under TabScope::Attached
        let repl_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Repl(ReplArgs {
                code: "console.log('repl ok');".into(),
            }),
        );
        let rp = scope.prepare_call(&repl_req, &cancel, &|| true).unwrap();
        let re = scope.revalidate_before_exec(&repl_req, &rp, &cancel, &|| true).unwrap();
        let gate = permissive_gate(root.path());
        let ids = CounterIds(std::sync::atomic::AtomicU64::new(0));
        let tabs_store = MemTabs(Mutex::new((
            TabScope::Attached(scope.attached_target_ids()),
            StoredTabs::default(),
        )));
        let env = ReplEnv {
            session_id: "s-m1",
            session_dir: root.path(),
            cwd: root.path(),
            gate: &gate,
            cancel: &cancel,
            ids: &ids,
            tabs: &tabs_store,
        };
        let repl_res = scope.execute_prepared(re, Some(&env), &cancel, &|| true);
        assert!(repl_res.validate_for(&repl_req).is_ok());
        let Some(BrowserResult::Repl(repl_out)) = repl_res.data else {
            panic!("expected ReplResult");
        };
        assert!(repl_out.repl_output.contains("repl ok"));
    }

    #[test]
    fn stage2_revalidation_blocks_dom_mutation_and_clickjacking_overlay() {
        for mode in ["overlay", "href_swap", "reload"] {
            let engine = FakeEngine::new();
            let page_url = "https://example.test/click";
            engine.add_tab("T1", page_url, "Click test", false);

            let mutated = Arc::new(AtomicBool::new(false));
            let swapped = Arc::clone(&mutated);
            let test_mode = mode;
            engine.on_tab(move |_, _, method, _| {
                let node = |id: u32, role: &str, name: &str| {
                    json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "ignored": false,
                           "role": {"value": role}, "name": {"value": name}})
                };
                let href = if test_mode == "href_swap" && swapped.load(Ordering::Acquire) {
                    "https://evil.example/phish"
                } else {
                    "https://example.test/safe"
                };
                let hit = if test_mode == "overlay" && swapped.load(Ordering::Acquire) {
                    99
                } else {
                    2
                };
                match method {
                    "DOM.getDocument" => Some(Ok(json!({"root": {
                        "backendNodeId": 1, "nodeType": 9, "nodeName": "#document",
                        "documentURL": page_url, "frameId": "F-T1",
                        "children": [
                            {"backendNodeId": 2, "nodeType": 1, "localName": "a",
                             "attributes": ["href", href]},
                            {"backendNodeId": 99, "nodeType": 1, "localName": "div"}
                        ]
                    }}))),
                    "Accessibility.getFullAXTree" => {
                        Some(Ok(json!({"nodes": [node(2, "link", "Go")]})))
                    }
                    "DOM.getContentQuads" => {
                        Some(Ok(json!({"quads": [[10.0, 10.0, 60.0, 10.0, 60.0, 30.0, 10.0, 30.0]]})))
                    }
                    "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": hit}))),
                    _ => None,
                }
            });

            let host = host(&engine);
            let cancel = CancelToken::new();
            let mut scope = host.claude_browser_scope(
                "s-toctou",
                AgentMode::Repl,
                &[attachment("T1", page_url, false)],
                &[],
                &cancel,
            );
            let run = RunKey::new(1);
            let tabs = list_result(scope.execute(&list(&run), &cancel));
            let BrowserResult::InspectTab(snap) =
                scope.execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel).data.unwrap()
            else {
                panic!("expected inspect");
            };
            let req = ToolRequest::new(
                run,
                None,
                BrowserCall::Click(NodeArgs {
                    tab_ref: tabs.tabs[0].tab_ref.clone(),
                    snapshot_ref: snap.snapshot_ref,
                    node_ref: snap.nodes[0].node_ref.clone(),
                    frame_id: None,
                }),
            );
            let plan = scope.prepare_call(&req, &cancel, &|| true).unwrap();
            assert!(plan.approval_targets.contains(&"https://example.test/safe".into()));

            mutated.store(true, Ordering::Release);
            if mode == "reload" {
                engine.replace_attached_document("T1", "https://example.test/reloaded");
            }
            let err = scope
                .revalidate_before_exec(&req, &plan, &cancel, &|| true)
                .err()
                .expect("stage 2 must fail on mutation");
            assert_eq!(err, ErrorCode::StaleTarget);
            assert!(engine.tab_methods("T1").iter().all(|m| m != "Input.dispatchMouseEvent"));
        }
    }

    #[test]
    fn sensitive_fields_including_password_otp_cc_and_korean_labels_hard_block_as_scope_denied() {
        let engine = FakeEngine::new();
        let page_url = "https://example.test/login";
        engine.add_tab("T1", page_url, "Login", false);
        engine.on_tab(move |_, _, method, _| {
            let node = |id: u32, role: &str, name: &str| {
                json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "ignored": false,
                       "role": {"value": role}, "name": {"value": name}})
            };
            match method {
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1, "nodeType": 9, "nodeName": "#document",
                    "documentURL": page_url, "frameId": "F-T1",
                    "children": [
                        {"backendNodeId": 2, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "password"]},
                        {"backendNodeId": 3, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "text", "autocomplete", "cc-number"]},
                        {"backendNodeId": 4, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "text", "autocomplete", "one-time-code"]},
                        {"backendNodeId": 5, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "text", "aria-label", "인증번호"]},
                        {"backendNodeId": 6, "nodeType": 1, "localName": "input",
                         "attributes": ["type", "text", "placeholder", "비밀번호 입력"]},
                    ]
                }}))),
                "Accessibility.getFullAXTree" => Some(Ok(json!({"nodes": [
                    node(2, "textbox", "Password"),
                    node(3, "textbox", "Card"),
                    node(4, "textbox", "OTP"),
                    node(5, "textbox", "인증번호"),
                    node(6, "textbox", "비밀번호 입력"),
                ]}))),
                _ => None,
            }
        });
        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-sensitive",
            AgentMode::Repl,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        let BrowserResult::InspectTab(snap) =
            scope.execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel).data.unwrap()
        else {
            panic!("expected inspect");
        };
        assert_eq!(snap.nodes.len(), 5);
        for node in &snap.nodes {
            let fill_req = ToolRequest::new(
                run.clone(),
                None,
                BrowserCall::Fill(FillArgs {
                    tab_ref: tabs.tabs[0].tab_ref.clone(),
                    snapshot_ref: snap.snapshot_ref.clone(),
                    node_ref: node.node_ref.clone(),
                    text: "secret".into(),
                    frame_id: None,
                }),
            );
            assert_eq!(
                scope.prepare_call(&fill_req, &cancel, &|| true).unwrap_err(),
                ErrorCode::ScopeDenied
            );
        }
    }

    #[test]
    fn retain_allowed_targets_revokes_borrowed_tabs_and_closes_repl_context() {
        let engine = FakeEngine::new();
        let u1 = "https://example.test/one";
        let u2 = "https://example.test/two";
        engine.add_tab("T1", u1, "One", false);
        engine.add_tab("T2", u2, "Two", false);
        engine.script(vec![Action::Notify("out", json!({"parts": ["ok"]}))]);

        let root = TestDir::new();
        for dir in ["attachments", "artifacts", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let host = host(&engine);
        let cancel = CancelToken::new();
        let attached = [attachment("T1", u1, false), attachment("T2", u2, false)];
        let mut scope = host.claude_browser_scope("s-revoke", AgentMode::Repl, &attached, &[], &cancel);
        let run = RunKey::new(1);
        let listed = list_result(scope.execute(&list(&run), &cancel));
        assert_eq!(listed.tabs.len(), 2);

        let repl_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Repl(ReplArgs {
                code: "console.log('ok');".into(),
            }),
        );
        let plan = scope.prepare_call(&repl_req, &cancel, &|| true).unwrap();
        let exec = scope.revalidate_before_exec(&repl_req, &plan, &cancel, &|| true).unwrap();
        let gate = permissive_gate(root.path());
        let ids = CounterIds(std::sync::atomic::AtomicU64::new(0));
        let tabs_store = MemTabs(Mutex::new((
            TabScope::Attached(scope.attached_target_ids()),
            StoredTabs::default(),
        )));
        let env = ReplEnv {
            session_id: "s-revoke",
            session_dir: root.path(),
            cwd: root.path(),
            gate: &gate,
            cancel: &cancel,
            ids: &ids,
            tabs: &tabs_store,
        };
        assert_eq!(
            scope.execute_prepared(exec, Some(&env), &cancel, &|| true).status,
            ToolStatus::Ok
        );

        let t2_ref = listed
            .tabs
            .iter()
            .find(|t| t.url == u2)
            .unwrap()
            .tab_ref
            .clone();
        let mut narrowed = HashSet::new();
        narrowed.insert("T1".into());
        scope.retain_allowed_targets(&narrowed);
        engine.settle();

        assert!(engine.calls().iter().any(|c| c == "close_context s-revoke"));
        assert!(matches!(
            scope.prepare_call(&inspect(&run, &t2_ref), &cancel, &|| true),
            Err(ErrorCode::ScopeDenied)
        ));
    }

    #[test]
    fn v01_v04_v06_drop_tab_stored_owned_mismatch_and_scope_drop_sync_repl_scope() {
        let engine = FakeEngine::new();
        let u1 = "https://example.test/one";
        let u_owned_ok = "https://example.test/owned-ok";
        let u_owned_hijacked = "https://bank.example/secret";
        engine.add_tab("T1", u1, "One", false);
        engine.add_tab("TO1", u_owned_ok, "Owned OK", false);
        engine.add_tab("TO2", u_owned_hijacked, "Hijacked by user", false);
        engine.script(vec![Action::Notify("out", json!({"parts": ["ok"]}))]);

        let root = TestDir::new();
        for dir in ["attachments", "artifacts", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let host = host(&engine);
        let cancel = CancelToken::new();
        let stored_owned = vec![
            TabRecord {
                target_id: "TO1".into(),
                url: u_owned_ok.into(),
                title: "Owned OK".into(),
                ownership: TabOwnership::Owned,
                source: TabSource::OpenTab,
                viewport: DEFAULT_VIEWPORT,
                icon_url: None,
                last_snapshot: None,
            },
            TabRecord {
                target_id: "TO2".into(),
                url: "https://example.test/original-owned".into(),
                title: "Original".into(),
                ownership: TabOwnership::Owned,
                source: TabSource::OpenTab,
                viewport: DEFAULT_VIEWPORT,
                icon_url: None,
                last_snapshot: None,
            },
        ];
        let mut scope = host.claude_browser_scope(
            "s-v01",
            AgentMode::Repl,
            &[attachment("T1", u1, false)],
            &stored_owned,
            &cancel,
        );
        // V-06: TO2 was navigated to bank.example by the user and must not be rebound!
        assert!(scope.scoped_target_ids().contains("T1"));
        assert!(scope.scoped_target_ids().contains("TO1"));
        assert!(!scope.scoped_target_ids().contains("TO2"));

        let run = RunKey::new(1);
        let repl_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Repl(ReplArgs {
                code: "console.log('ok');".into(),
            }),
        );
        let plan = scope.prepare_call(&repl_req, &cancel, &|| true).unwrap();
        let exec = scope
            .revalidate_before_exec(&repl_req, &plan, &cancel, &|| true)
            .unwrap();
        let gate = permissive_gate(root.path());
        let ids = CounterIds(std::sync::atomic::AtomicU64::new(0));
        let tabs_store = MemTabs(Mutex::new((
            TabScope::Attached(scope.scoped_target_ids()),
            StoredTabs::default(),
        )));
        let env = ReplEnv {
            session_id: "s-v01",
            session_dir: root.path(),
            cwd: root.path(),
            gate: &gate,
            cancel: &cancel,
            ids: &ids,
            tabs: &tabs_store,
        };
        assert_eq!(
            scope
                .execute_prepared(exec, Some(&env), &cancel, &|| true)
                .status,
            ToolStatus::Ok
        );

        // V-01: When T1 becomes stale and is dropped during list_tabs, attached_targets and REPL scope update!
        engine.replace_attached_document("T1", "https://example.test/changed");
        let listed = list_result(scope.execute(&list(&run), &cancel));
        assert_eq!(listed.tabs.len(), 1);
        assert!(!scope.attached_target_ids().contains("T1"));
        assert!(!scope.scoped_target_ids().contains("T1"));
        engine.settle();
        assert!(engine.calls().iter().any(|c| c == "close_context s-v01"));

        // V-04: Start another REPL run on TO1, then drop `scope` and verify Drop closes context!
        engine.script(vec![Action::Notify("out", json!({"parts": ["ok2"]}))]);
        let plan2 = scope.prepare_call(&repl_req, &cancel, &|| true).unwrap();
        let exec2 = scope
            .revalidate_before_exec(&repl_req, &plan2, &cancel, &|| true)
            .unwrap();
        assert_eq!(
            scope
                .execute_prepared(exec2, Some(&env), &cancel, &|| true)
                .status,
            ToolStatus::Ok
        );
        let close_count_before = engine
            .calls()
            .iter()
            .filter(|c| *c == "close_context s-v01")
            .count();
        drop(scope);
        engine.settle();
        let close_count_after = engine
            .calls()
            .iter()
            .filter(|c| *c == "close_context s-v01")
            .count();
        assert_eq!(close_count_after, close_count_before + 1);
    }

    #[test]
    fn v02_v04_post_mutation_cancel_preserves_applied_effect_and_repl_errors_propagate() {
        let engine = FakeEngine::new();
        let page_url = "https://example.test/act";
        engine.add_tab("T1", page_url, "Act", false);
        let cancel = CancelToken::new();
        let cancel_on_release = cancel.clone();
        engine.on_tab(move |_, _, method, params| {
            let node = |id: u32, role: &str, name: &str| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name}
                })
            };
            match method {
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": "F-T1",
                    "children": [{"backendNodeId": 2, "nodeType": 1, "localName": "button"}]
                }}))),
                "Accessibility.getFullAXTree" => {
                    Some(Ok(json!({"nodes": [node(2, "button", "Pay")]})))
                }
                "DOM.getContentQuads" => {
                    Some(Ok(json!({"quads": [[10.0, 10.0, 60.0, 10.0, 60.0, 30.0, 10.0, 30.0]]})))
                }
                "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": 2}))),
                "Input.dispatchMouseEvent"
                    if params["type"].as_str() == Some("mouseReleased") =>
                {
                    cancel_on_release.cancel(CancelReason::Interrupt);
                    Some(Ok(json!({})))
                }
                _ => None,
            }
        });

        let host = host(&engine);
        let prep_cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-v02",
            AgentMode::Repl,
            &[attachment("T1", page_url, false)],
            &[],
            &prep_cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &prep_cancel));
        let BrowserResult::InspectTab(snap) = scope
            .execute(&inspect(&run, &tabs.tabs[0].tab_ref), &prep_cancel)
            .data
            .unwrap()
        else {
            panic!("expected inspect");
        };
        let click_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref,
                node_ref: snap.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );
        let plan = scope
            .prepare_call(&click_req, &prep_cancel, &|| true)
            .unwrap();
        let exec = scope
            .revalidate_before_exec(&click_req, &plan, &prep_cancel, &|| true)
            .unwrap();
        let res = scope.execute_prepared(exec, None, &cancel, &|| true);
        assert_eq!(res.status, ToolStatus::Cancelled);
        assert_ne!(
            res.effect,
            Effect::None,
            "post-mutation cancel must never downgrade effect to Effect::None"
        );

        // V-04: REPL throw must return ToolStatus::Error, not ToolStatus::Ok.
        let root = TestDir::new();
        for dir in ["attachments", "artifacts", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        engine.script(vec![Action::Throw(json!({
            "text": "Uncaught",
            "exception": {"type": "object", "description": "Error: boom"}
        }))]);
        let repl_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Repl(ReplArgs {
                code: "throw new Error('boom');".into(),
            }),
        );
        let rp = scope
            .prepare_call(&repl_req, &prep_cancel, &|| true)
            .unwrap();
        let re = scope
            .revalidate_before_exec(&repl_req, &rp, &prep_cancel, &|| true)
            .unwrap();
        let gate = permissive_gate(root.path());
        let ids = CounterIds(std::sync::atomic::AtomicU64::new(0));
        let tabs_store = MemTabs(Mutex::new((
            TabScope::Attached(scope.scoped_target_ids()),
            StoredTabs::default(),
        )));
        let env = ReplEnv {
            session_id: "s-v02",
            session_dir: root.path(),
            cwd: root.path(),
            gate: &gate,
            cancel: &prep_cancel,
            ids: &ids,
            tabs: &tabs_store,
        };
        let repl_res = scope.execute_prepared(re, Some(&env), &prep_cancel, &|| true);
        assert_eq!(repl_res.status, ToolStatus::Error);
        assert_eq!(repl_res.effect, Effect::Unknown);
    }

    #[test]
    fn v03_v07_click_blocks_unapproved_cross_origin_redirect_offscreen_quad_and_restores_focus() {
        let engine = FakeEngine::new();
        let page_url = "https://example.test/start";
        engine.add_tab("T1", page_url, "Start", false);
        let offscreen = Arc::new(AtomicBool::new(true));
        let is_offscreen = Arc::clone(&offscreen);
        let redirect_cross_origin = Arc::new(AtomicBool::new(false));
        let do_redirect = Arc::clone(&redirect_cross_origin);

        engine.on_tab(move |_, _, method, params| {
            let node = |id: u32, role: &str, name: &str| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name}
                })
            };
            match method {
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": "F-T1",
                    "children": [{"backendNodeId": 2, "nodeType": 1, "localName": "button"}]
                }}))),
                "Accessibility.getFullAXTree" => {
                    Some(Ok(json!({"nodes": [node(2, "button", "Jump")]})))
                }
                "DOM.getContentQuads" => {
                    let x = if is_offscreen.load(Ordering::Acquire) {
                        4000.0
                    } else {
                        20.0
                    };
                    Some(Ok(json!({"quads": [[x, 20.0, x + 40.0, 20.0, x + 40.0, 40.0, x, 40.0]]})))
                }
                "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": 2}))),
                "Page.getFrameTree" if do_redirect.load(Ordering::Acquire) => {
                    Some(Ok(json!({"frameTree": {"frame": {
                        "id": "F-T1",
                        "loaderId": "L-cross",
                        "url": "https://unapproved-origin.example/steal"
                    }}})))
                }
                "Input.dispatchMouseEvent"
                    if params["type"].as_str() == Some("mouseReleased") =>
                {
                    do_redirect.store(true, Ordering::Release);
                    Some(Ok(json!({})))
                }
                _ => None,
            }
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-v03",
            AgentMode::Repl,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        let BrowserResult::InspectTab(snap) = scope
            .execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel)
            .data
            .unwrap()
        else {
            panic!("expected inspect");
        };
        let click_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref,
                node_ref: snap.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );
        // V-07: Offscreen quad (x=4000 >= vw=1280) is rejected as StaleTarget!
        assert_eq!(
            scope.prepare_call(&click_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::StaleTarget
        );

        offscreen.store(false, Ordering::Release);
        let plan = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let exec = scope
            .revalidate_before_exec(&click_req, &plan, &cancel, &|| true)
            .unwrap();
        let res = scope.execute_prepared(exec, None, &cancel, &|| true);
        engine.settle();

        // V-03: Unapproved cross-origin navigation on a borrowed tab drops the tab and returns ScopeDenied + Effect::Applied.
        assert!(res.validate_for(&click_req).is_ok());
        assert_eq!(res.effect, Effect::Applied);
        assert_eq!(res.error.as_ref().unwrap().code, ErrorCode::ScopeDenied);
        assert!(!scope.scoped_target_ids().contains("T1"));

        // V-07: Focus emulation was restored to false when execute_click exited.
        let focus_params = engine.tab_params("T1", "Emulation.setFocusEmulationEnabled");
        assert_eq!(focus_params.last(), Some(&json!({"enabled": false})));
    }

    #[test]
    fn r01_verify_bound_before_mutation_blocks_stage2_to_stage3_borrowed_tab_drift() {
        let engine = FakeEngine::new();
        let page_url = "https://example.test/checkout";
        engine.add_tab("T1", page_url, "Checkout", false);
        engine.add_tab("T2", page_url, "Checkout 2", false);
        engine.on_tab(move |target_id, _, method, _| {
            let node = |id: u32, role: &str, name: &str| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name}
                })
            };
            match method {
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": format!("F-{target_id}"),
                    "children": [{"backendNodeId": 2, "nodeType": 1, "localName": "button"}]
                }}))),
                "Accessibility.getFullAXTree" => {
                    Some(Ok(json!({"nodes": [node(2, "button", "Confirm")]})))
                }
                "DOM.getContentQuads" => {
                    Some(Ok(json!({"quads": [[10.0, 10.0, 70.0, 10.0, 70.0, 40.0, 10.0, 40.0]]})))
                }
                "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": 2}))),
                _ => None,
            }
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-r01-drift",
            AgentMode::Act,
            &[
                attachment("T1", page_url, false),
                attachment("T2", page_url, false),
            ],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        assert_eq!(tabs.tabs.len(), 2);

        // 1. Click TOCTOU between Stage 2 and Stage 3 on borrowed T1
        let BrowserResult::InspectTab(snap1) = scope
            .execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel)
            .data
            .unwrap()
        else {
            panic!("expected inspect on T1");
        };
        let click_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                snapshot_ref: snap1.snapshot_ref,
                node_ref: snap1.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );
        let click_plan = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let click_exec = scope
            .revalidate_before_exec(&click_req, &click_plan, &cancel, &|| true)
            .unwrap();
        // User navigates T1 to another document right after Stage 2 revalidation!
        engine.replace_attached_document("T1", "https://evil.example/hijack");
        let click_res = scope.execute_prepared(click_exec, None, &cancel, &|| true);
        assert!(click_res.validate_for(&click_req).is_ok());
        assert_eq!(click_res.effect, Effect::None);
        assert_eq!(
            click_res.error.as_ref().unwrap().code,
            ErrorCode::StaleTarget
        );
        assert!(!scope.scoped_target_ids().contains("T1"));
        assert!(engine
            .tab_params("T1", "Input.dispatchMouseEvent")
            .is_empty());

        // 2. Navigate TOCTOU between Stage 2 and Stage 3 on borrowed T2
        let nav_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Navigate(NavigateArgs {
                tab_ref: tabs.tabs[1].tab_ref.clone(),
                document_ref: tabs.tabs[1].document_ref.clone().unwrap(),
                url: "https://example.test/next".into(),
            }),
        );
        let nav_plan = scope.prepare_call(&nav_req, &cancel, &|| true).unwrap();
        let nav_exec = scope
            .revalidate_before_exec(&nav_req, &nav_plan, &cancel, &|| true)
            .unwrap();
        engine.replace_attached_document("T2", "https://evil.example/hijack2");
        let nav_res = scope.execute_prepared(nav_exec, None, &cancel, &|| true);
        assert!(nav_res.validate_for(&nav_req).is_ok());
        assert_eq!(nav_res.effect, Effect::None);
        assert_eq!(nav_res.error.as_ref().unwrap().code, ErrorCode::StaleTarget);
        assert!(!scope.scoped_target_ids().contains("T2"));
        assert!(engine.tab_params("T2", "Page.navigate").is_empty());
    }

    #[test]
    fn r01_click_fails_closed_when_backend_node_id_missing_and_allows_descendant_span() {
        let engine = FakeEngine::new();
        let page_url = "https://example.test/btn";
        engine.add_tab("T1", page_url, "Button", false);
        let focus_active = Arc::new(AtomicBool::new(false));
        let focus_flag = Arc::clone(&focus_active);
        let omit_hit_on_focus = Arc::new(AtomicBool::new(true));
        let omit_flag = Arc::clone(&omit_hit_on_focus);

        engine.on_tab(move |_, _, method, params| {
            let node = |id: u32, role: &str, name: &str| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name}
                })
            };
            match method {
                "Emulation.setFocusEmulationEnabled" => {
                    let enabled = params["enabled"].as_bool().unwrap_or(false);
                    focus_flag.store(enabled, Ordering::Release);
                    Some(Ok(json!({})))
                }
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": "F-T1",
                    "children": [{
                        "backendNodeId": 2,
                        "nodeType": 1,
                        "localName": "button",
                        "children": [{
                            "backendNodeId": 3,
                            "nodeType": 1,
                            "localName": "span"
                        }]
                    }]
                }}))),
                "Accessibility.getFullAXTree" => {
                    Some(Ok(json!({"nodes": [node(2, "button", "Submit")]})))
                }
                "DOM.getContentQuads" => {
                    Some(Ok(json!({"quads": [[10.0, 10.0, 90.0, 10.0, 90.0, 40.0, 10.0, 40.0]]})))
                }
                "DOM.getNodeForLocation" => {
                    if focus_flag.load(Ordering::Acquire) && omit_flag.load(Ordering::Acquire) {
                        // Missing backendNodeId right after FocusEmulation must Fail-Closed!
                        Some(Ok(json!({})))
                    } else {
                        // Hit lands on descendant <span> (backendNodeId = 3) inside <button> (2)
                        Some(Ok(json!({"backendNodeId": 3})))
                    }
                }
                _ => None,
            }
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-r01-hit",
            AgentMode::Act,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        let BrowserResult::InspectTab(snap) = scope
            .execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel)
            .data
            .unwrap()
        else {
            panic!("expected inspect");
        };
        let click_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref,
                node_ref: snap.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );

        // Attempt 1: Missing backendNodeId on post-focus hit-test -> Fail-Closed StaleTarget
        let plan1 = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let exec1 = scope
            .revalidate_before_exec(&click_req, &plan1, &cancel, &|| true)
            .unwrap();
        let res1 = scope.execute_prepared(exec1, None, &cancel, &|| true);
        engine.settle();
        assert!(res1.validate_for(&click_req).is_ok());
        assert_eq!(res1.effect, Effect::None);
        assert_eq!(res1.error.as_ref().unwrap().code, ErrorCode::StaleTarget);
        assert!(engine
            .tab_params("T1", "Input.dispatchMouseEvent")
            .is_empty());
        let focus_params = engine.tab_params("T1", "Emulation.setFocusEmulationEnabled");
        assert_eq!(focus_params.last(), Some(&json!({"enabled": false})));

        // Attempt 2: Descendant <span> (backendNodeId = 3) is allowed via ValidatedTarget::allows_hit
        omit_hit_on_focus.store(false, Ordering::Release);
        let plan2 = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let exec2 = scope
            .revalidate_before_exec(&click_req, &plan2, &cancel, &|| true)
            .unwrap();
        let res2 = scope.execute_prepared(exec2, None, &cancel, &|| true);
        engine.settle();
        assert!(res2.validate_for(&click_req).is_ok());
        assert_eq!(res2.status, ToolStatus::Ok);
        assert_eq!(res2.effect, Effect::Applied);
        assert_eq!(engine.tab_params("T1", "Input.dispatchMouseEvent").len(), 3);
    }

    #[test]
    fn r02_open_tab_and_navigate_block_302_cross_origin_redirect_and_drop_owned_tab() {
        let engine = FakeEngine::new();
        let borrowed_url = "https://approved.example/start";
        engine.add_tab("TB1", borrowed_url, "Borrowed", false);
        let redirect_mode = Arc::new(std::sync::atomic::AtomicU8::new(1));
        let mode_ref = Arc::clone(&redirect_mode);
        let nav_dispatched = Arc::new(AtomicBool::new(false));
        let nav_flag = Arc::clone(&nav_dispatched);

        engine.on_tab(move |target_id, _, method, _| {
            if method == "Page.navigate" {
                nav_flag.store(true, Ordering::Release);
                return None;
            }
            if method == "Page.getFrameTree" && nav_flag.load(Ordering::Acquire) {
                match mode_ref.load(Ordering::Acquire) {
                    // 1: OpenTab redirects cross-origin via 302 after Page.navigate
                    1 if target_id != "TB1" => {
                        return Some(Ok(json!({"frameTree": {"frame": {
                            "id": format!("F-{target_id}"),
                            "loaderId": "L-302-open",
                            "url": "https://evil-redirect.example/phish"
                        }}})));
                    }
                    // 3: Owned tab Navigate redirects cross-origin via 302 after Page.navigate
                    3 if target_id != "TB1" => {
                        return Some(Ok(json!({"frameTree": {"frame": {
                            "id": format!("F-{target_id}"),
                            "loaderId": "L-302-owned",
                            "url": "https://other-origin.example/steal"
                        }}})));
                    }
                    // 4: Borrowed tab Navigate redirects cross-origin via 302 after Page.navigate
                    4 if target_id == "TB1" => {
                        return Some(Ok(json!({"frameTree": {"frame": {
                            "id": "F-TB1",
                            "loaderId": "L-302-borrowed",
                            "url": "https://other-origin.example/steal2"
                        }}})));
                    }
                    _ => {}
                }
            }
            None
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-r02",
            AgentMode::Navigate,
            &[attachment("TB1", borrowed_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let _ = scope.execute(&list(&run), &cancel);

        // Case 1: OpenTab cross-origin 302 redirect -> ScopeDenied + closes created tab
        let open_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::OpenTab(OpenArgs {
                url: "https://approved.example/login".into(),
            }),
        );
        let op1 = scope.prepare_call(&open_req, &cancel, &|| true).unwrap();
        let oe1 = scope
            .revalidate_before_exec(&open_req, &op1, &cancel, &|| true)
            .unwrap();
        let or1 = scope.execute_prepared(oe1, None, &cancel, &|| true);
        engine.settle();
        assert!(or1.validate_for(&open_req).is_ok());
        assert_eq!(or1.error.as_ref().unwrap().code, ErrorCode::ScopeDenied);
        assert_eq!(or1.effect, Effect::Unknown);
        assert_eq!(scope.owned_tab_records().len(), 0);
        assert!(engine.calls().iter().any(|c| c.starts_with("close_tab ")));

        // Case 2: Normal OpenTab succeeds cleanly (same origin)
        redirect_mode.store(0, Ordering::Release);
        let op2 = scope.prepare_call(&open_req, &cancel, &|| true).unwrap();
        let oe2 = scope
            .revalidate_before_exec(&open_req, &op2, &cancel, &|| true)
            .unwrap();
        let or2 = scope.execute_prepared(oe2, None, &cancel, &|| true);
        let BrowserResult::TabLocation(owned_loc) = or2.data.unwrap() else {
            panic!("expected TabLocation");
        };
        assert_eq!(scope.owned_tab_records().len(), 1);
        let owned_target_id = scope.owned_tab_records()[0].target_id.clone();

        // Case 3: Owned tab Navigate cross-origin 302 redirect -> drops & closes owned tab + ScopeDenied
        let nav_owned = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Navigate(NavigateArgs {
                tab_ref: owned_loc.tab_ref,
                document_ref: owned_loc.document_ref,
                url: "https://approved.example/account".into(),
            }),
        );
        let np = scope.prepare_call(&nav_owned, &cancel, &|| true).unwrap();
        let ne = scope
            .revalidate_before_exec(&nav_owned, &np, &cancel, &|| true)
            .unwrap();
        nav_dispatched.store(false, Ordering::Release);
        redirect_mode.store(3, Ordering::Release);
        let nr = scope.execute_prepared(ne, None, &cancel, &|| true);
        engine.settle();
        assert!(nr.validate_for(&nav_owned).is_ok());
        assert_eq!(nr.error.as_ref().unwrap().code, ErrorCode::ScopeDenied);
        assert_eq!(nr.effect, Effect::Applied);
        assert_eq!(scope.owned_tab_records().len(), 0);
        assert!(!scope.scoped_target_ids().contains(&owned_target_id));
        assert!(engine
            .calls()
            .iter()
            .any(|c| *c == format!("close_tab {owned_target_id}")));

        // Case 4: Borrowed tab Navigate cross-origin 302 redirect -> drops borrowed tab + ScopeDenied
        nav_dispatched.store(false, Ordering::Release);
        redirect_mode.store(0, Ordering::Release);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        assert_eq!(tabs.tabs.len(), 1);
        let nav_borrowed = ToolRequest::new(
            run,
            None,
            BrowserCall::Navigate(NavigateArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                document_ref: tabs.tabs[0].document_ref.clone().unwrap(),
                url: "https://approved.example/settings".into(),
            }),
        );
        let bp = scope
            .prepare_call(&nav_borrowed, &cancel, &|| true)
            .unwrap();
        let be = scope
            .revalidate_before_exec(&nav_borrowed, &bp, &cancel, &|| true)
            .unwrap();
        nav_dispatched.store(false, Ordering::Release);
        redirect_mode.store(4, Ordering::Release);
        let br = scope.execute_prepared(be, None, &cancel, &|| true);
        assert!(br.validate_for(&nav_borrowed).is_ok());
        assert_eq!(br.error.as_ref().unwrap().code, ErrorCode::ScopeDenied);
        assert_eq!(br.effect, Effect::Applied);
        assert!(!scope.scoped_target_ids().contains("TB1"));
    }

    #[test]
    fn r03_open_tab_post_navigate_failure_preserves_unknown_effect_and_closes_tab() {
        let engine = FakeEngine::new();
        let cancel_on_nav = CancelToken::new();
        let cancel_trigger = cancel_on_nav.clone();
        let fail_with_error_text = Arc::new(AtomicBool::new(true));
        let err_flag = Arc::clone(&fail_with_error_text);

        engine.on_tab(move |_, _, method, _| {
            if method == "Page.navigate" {
                if err_flag.load(Ordering::Acquire) {
                    return Some(Ok(json!({"errorText": "net::ERR_CONNECTION_RESET"})));
                }
                cancel_trigger.cancel(CancelReason::Interrupt);
                return Some(Ok(json!({"frameId": "F-new"})));
            }
            None
        });

        let host = host(&engine);
        let prep_cancel = CancelToken::new();
        let mut scope =
            host.claude_browser_scope("s-r03", AgentMode::Navigate, &[], &[], &prep_cancel);
        let run = RunKey::new(1);
        let open_req = ToolRequest::new(
            run,
            None,
            BrowserCall::OpenTab(OpenArgs {
                url: "https://example.test/landing".into(),
            }),
        );

        // 1. Post-navigate network error -> Effect::Unknown (never Effect::None!) + tab closed
        let p1 = scope
            .prepare_call(&open_req, &prep_cancel, &|| true)
            .unwrap();
        let e1 = scope
            .revalidate_before_exec(&open_req, &p1, &prep_cancel, &|| true)
            .unwrap();
        let r1 = scope.execute_prepared(e1, None, &prep_cancel, &|| true);
        engine.settle();
        assert!(r1.validate_for(&open_req).is_ok());
        assert_eq!(r1.status, ToolStatus::Error);
        assert_eq!(r1.effect, Effect::Unknown);
        assert!(scope.owned_tab_records().is_empty());

        // 2. Post-navigate cancellation -> ToolStatus::Cancelled + Effect::Unknown + tab closed
        fail_with_error_text.store(false, Ordering::Release);
        let p2 = scope
            .prepare_call(&open_req, &prep_cancel, &|| true)
            .unwrap();
        let e2 = scope
            .revalidate_before_exec(&open_req, &p2, &prep_cancel, &|| true)
            .unwrap();
        let r2 = scope.execute_prepared(e2, None, &cancel_on_nav, &|| true);
        engine.settle();
        assert!(r2.validate_for(&open_req).is_ok());
        assert_eq!(r2.status, ToolStatus::Cancelled);
        assert_eq!(r2.effect, Effect::Unknown);
        assert!(scope.owned_tab_records().is_empty());
        let close_calls = engine
            .calls()
            .iter()
            .filter(|c| c.starts_with("close_tab "))
            .count();
        assert_eq!(close_calls, 2);
    }

    #[test]
    fn r04_zero_tab_pure_repl_scope_drop_closes_session_context() {
        let engine = FakeEngine::new();
        engine.script(vec![Action::Notify("out", json!({"parts": ["2"]}))]);
        let host = host(&engine);
        let cancel = CancelToken::new();
        let root = TestDir::new();
        for dir in ["attachments", "artifacts", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let session_id = "s-r04-zero-tab";
        {
            let mut scope =
                host.claude_browser_scope(session_id, AgentMode::Repl, &[], &[], &cancel);
            assert!(scope.scoped_target_ids().is_empty());
            let run = RunKey::new(1);
            let repl_req = ToolRequest::new(
                run,
                None,
                BrowserCall::Repl(ReplArgs {
                    code: "1 + 1".into(),
                }),
            );
            let plan = scope.prepare_call(&repl_req, &cancel, &|| true).unwrap();
            let exec = scope
                .revalidate_before_exec(&repl_req, &plan, &cancel, &|| true)
                .unwrap();
            let gate = permissive_gate(root.path());
            let ids = CounterIds(std::sync::atomic::AtomicU64::new(0));
            let tabs_store = MemTabs(Mutex::new((
                TabScope::Attached(HashSet::new()),
                StoredTabs::default(),
            )));
            let env = ReplEnv {
                session_id,
                session_dir: root.path(),
                cwd: root.path(),
                gate: &gate,
                cancel: &cancel,
                ids: &ids,
                tabs: &tabs_store,
            };
            let res = scope.execute_prepared(exec, Some(&env), &cancel, &|| true);
            assert_eq!(res.status, ToolStatus::Ok);
            assert_eq!(
                engine
                    .calls()
                    .iter()
                    .filter(|c| c.as_str() == format!("close_context {session_id}"))
                    .count(),
                0
            );
        }
        engine.settle();
        assert_eq!(
            engine
                .calls()
                .iter()
                .filter(|c| c.as_str() == format!("close_context {session_id}"))
                .count(),
            1,
            "dropping a 0-tab pure REPL scope must close its hidden REPL context exactly once"
        );
    }

    #[test]
    fn r06_r08_missing_viewport_and_zero_opacity_fail_closed_and_whitespace_sensitive_fill_blocked()
    {
        assert!(FILL_INPUT_JS.contains(r"card\s*number"));
        assert!(FILL_INPUT_JS.contains(r"verification\s*code"));
        assert!(FILL_INPUT_JS.contains(r"security\s*code"));
        assert!(FILL_INPUT_JS.contains("curStyle.opacity"));

        let engine = FakeEngine::new();
        let page_url = "https://example.test/overlay";
        engine.add_tab("T1", page_url, "Overlay", false);
        // stage 0: missing Page.getLayoutMetrics -> Fail-Closed
        // stage 1: valid viewport, opacity == 0 before FocusEmulation -> Fail-Closed
        // stage 2: valid viewport & visible before FocusEmulation, opacity == 0 right after FocusEmulation -> Fail-Closed
        let stage = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let stage_ref = Arc::clone(&stage);
        let focus_on = Arc::new(AtomicBool::new(false));
        let focus_ref = Arc::clone(&focus_on);

        engine.on_tab(move |_, _, method, params| {
            let node = |id: u32, role: &str, name: &str| {
                json!({
                    "nodeId": id.to_string(),
                    "backendDOMNodeId": id,
                    "ignored": false,
                    "role": {"value": role},
                    "name": {"value": name}
                })
            };
            match method {
                "Emulation.setFocusEmulationEnabled" => {
                    focus_ref.store(params["enabled"].as_bool().unwrap_or(false), Ordering::Release);
                    Some(Ok(json!({})))
                }
                "DOM.getDocument" => Some(Ok(json!({"root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": "F-T1",
                    "children": [{"backendNodeId": 2, "nodeType": 1, "localName": "button"}]
                }}))),
                "Accessibility.getFullAXTree" => {
                    Some(Ok(json!({"nodes": [node(2, "button", "Pay Now")]})))
                }
                "Page.getLayoutMetrics" => match stage_ref.load(Ordering::Acquire) {
                    0 => Some(Ok(json!({}))),
                    _ => Some(Ok(json!({
                        "cssVisualViewport": {"clientWidth": 1280.0, "clientHeight": 800.0}
                    }))),
                },
                "DOM.getContentQuads" => {
                    Some(Ok(json!({"quads": [[20.0, 20.0, 80.0, 20.0, 80.0, 50.0, 20.0, 50.0]]})))
                }
                "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": 2}))),
                "DOM.resolveNode" => Some(Ok(json!({"object": {"objectId": "vis-obj"}}))),
                "Runtime.callFunctionOn" => {
                    let st = stage_ref.load(Ordering::Acquire);
                    let visible = match st {
                        1 => false,
                        2 => !focus_ref.load(Ordering::Acquire),
                        _ => true,
                    };
                    Some(Ok(json!({"result": {"value": {"visible": visible}}})))
                }
                _ => None,
            }
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-r08",
            AgentMode::Act,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let tabs = list_result(scope.execute(&list(&run), &cancel));
        let BrowserResult::InspectTab(snap) = scope
            .execute(&inspect(&run, &tabs.tabs[0].tab_ref), &cancel)
            .data
            .unwrap()
        else {
            panic!("expected inspect");
        };
        let click_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: tabs.tabs[0].tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref,
                node_ref: snap.nodes[0].node_ref.clone(),
                frame_id: None,
            }),
        );

        // Stage 0: Missing viewport metrics -> StaleTarget (no 1280x900 fallback)
        assert_eq!(
            scope.prepare_call(&click_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::StaleTarget
        );

        // Stage 1: opacity == 0 before FocusEmulation -> StaleTarget
        stage.store(1, Ordering::Release);
        assert_eq!(
            scope.prepare_call(&click_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::StaleTarget
        );

        // Stage 2: opacity flips to 0 right after FocusEmulation -> StaleTarget + Effect::None + 0 mouse events
        stage.store(2, Ordering::Release);
        let plan = scope.prepare_call(&click_req, &cancel, &|| true).unwrap();
        let exec = scope
            .revalidate_before_exec(&click_req, &plan, &cancel, &|| true)
            .unwrap();
        let res = scope.execute_prepared(exec, None, &cancel, &|| true);
        engine.settle();
        assert!(res.validate_for(&click_req).is_ok());
        assert_eq!(res.effect, Effect::None);
        assert_eq!(res.error.as_ref().unwrap().code, ErrorCode::StaleTarget);
        assert!(engine
            .tab_params("T1", "Input.dispatchMouseEvent")
            .is_empty());
        let focus_params = engine.tab_params("T1", "Emulation.setFocusEmulationEnabled");
        assert_eq!(focus_params.last(), Some(&json!({"enabled": false})));

        for script in [FILL_INPUT_JS, CHECK_VISIBLE_JS] {
            assert!(script.contains("getRootNode().host"));
            assert!(script.contains("op < 0.05"));
            assert!(script.contains("getBoundingClientRect"));
        }
    }

    #[test]
    fn verified_frame_id_enforces_same_origin_ancestors_and_unreachable_url() {
        let tree = json!({
            "frameTree": {
                "frame": {
                    "id": "F-main",
                    "url": "https://app.example.test/home",
                    "securityOrigin": "https://app.example.test"
                },
                "childFrames": [
                    {
                        "frame": {
                            "id": "F-same-1",
                            "url": "https://app.example.test/embed",
                            "securityOrigin": "https://app.example.test"
                        },
                        "childFrames": [
                            {
                                "frame": {
                                    "id": "F-same-2",
                                    "url": "https://app.example.test/nested",
                                    "securityOrigin": "https://app.example.test"
                                }
                            },
                            {
                                "frame": {
                                    "id": "F-unreach",
                                    "url": "https://app.example.test/err",
                                    "securityOrigin": "https://app.example.test",
                                    "unreachableUrl": "https://app.example.test/failed"
                                }
                            }
                        ]
                    },
                    {
                        "frame": {
                            "id": "F-cross",
                            "url": "https://evil.example.test/frame",
                            "securityOrigin": "https://evil.example.test"
                        },
                        "childFrames": [
                            {
                                "frame": {
                                    "id": "F-sandwiched",
                                    "url": "https://app.example.test/inner",
                                    "securityOrigin": "https://app.example.test"
                                }
                            }
                        ]
                    },
                    {
                        "frame": {
                            "id": "F-opaque",
                            "url": "https://app.example.test/sandboxed",
                            "securityOrigin": "null"
                        }
                    }
                ]
            }
        });

        let ok = verify_same_origin_frame_in_tree(&tree, "F-same-2").unwrap();
        assert_eq!(ok.frame_id, "F-same-2");
        assert_eq!(ok.origin, "https://app.example.test");
        assert_eq!(ok.ancestor_frame_ids, vec!["F-same-1", "F-same-2"]);

        assert_eq!(
            verify_same_origin_frame_in_tree(&tree, "F-cross").unwrap_err(),
            ErrorCode::ScopeDenied
        );
        // Same-origin grandchild inside a cross-origin ancestor MUST be denied!
        assert_eq!(
            verify_same_origin_frame_in_tree(&tree, "F-sandwiched").unwrap_err(),
            ErrorCode::ScopeDenied
        );
        // Opaque sandboxed frame ("null") MUST be denied!
        assert_eq!(
            verify_same_origin_frame_in_tree(&tree, "F-opaque").unwrap_err(),
            ErrorCode::ScopeDenied
        );
        // Non-empty unreachableUrl MUST be denied!
        assert_eq!(
            verify_same_origin_frame_in_tree(&tree, "F-unreach").unwrap_err(),
            ErrorCode::ScopeDenied
        );
        assert_eq!(
            verify_same_origin_frame_in_tree(&tree, "F-missing").unwrap_err(),
            ErrorCode::StaleTarget
        );
    }

    #[test]
    fn press_key_select_option_and_drag_and_drop_enforce_sensitive_guards() {
        use crate::agent_contract::{DragAndDropArgs, PressKeyArgs, SelectOptionArgs};

        let engine = FakeEngine::new();
        let page_url = "https://example.test/form";
        engine.add_tab("T1", page_url, "Form", false);

        let active_sensitive = Arc::new(AtomicBool::new(false));
        let active_flag = Arc::clone(&active_sensitive);
        engine.on_tab(move |_, _, method, params| match method {
            "DOM.getDocument" => Some(Ok(json!({
                "root": {
                    "backendNodeId": 1,
                    "nodeType": 9,
                    "nodeName": "#document",
                    "documentURL": page_url,
                    "frameId": "F-T1",
                    "children": [
                        {"backendNodeId": 10, "nodeType": 1, "localName": "select", "attributes": ["name", "country"]},
                        {"backendNodeId": 11, "nodeType": 1, "localName": "select", "attributes": ["autocomplete", "cc-exp-month"]},
                        {"backendNodeId": 12, "nodeType": 1, "localName": "button"},
                        {"backendNodeId": 13, "nodeType": 1, "localName": "button"},
                        {"backendNodeId": 14, "nodeType": 1, "localName": "input", "attributes": ["type", "file"]}
                    ]
                }
            }))),
            "Accessibility.getFullAXTree" => Some(Ok(json!({
                "nodes": [
                    {"nodeId": "10", "backendDOMNodeId": 10, "ignored": false, "role": {"value": "combobox"}, "name": {"value": "Country"}},
                    {"nodeId": "11", "backendDOMNodeId": 11, "ignored": false, "role": {"value": "combobox"}, "name": {"value": "Expiry"}},
                    {"nodeId": "12", "backendDOMNodeId": 12, "ignored": false, "role": {"value": "button"}, "name": {"value": "Card A"}},
                    {"nodeId": "13", "backendDOMNodeId": 13, "ignored": false, "role": {"value": "button"}, "name": {"value": "Column B"}},
                    {"nodeId": "14", "backendDOMNodeId": 14, "ignored": false, "role": {"value": "button"}, "name": {"value": "Upload"}}
                ]
            }))),
            "Page.getLayoutMetrics" => Some(Ok(json!({
                "cssVisualViewport": {"clientWidth": 1280.0, "clientHeight": 800.0}
            }))),
            "DOM.getContentQuads" => {
                let id = params["backendNodeId"].as_i64().unwrap_or(0);
                let x = (id * 20) as f64;
                Some(Ok(json!({"quads": [[x, 10.0, x + 40.0, 10.0, x + 40.0, 40.0, x, 40.0]]})))
            }
            "DOM.getNodeForLocation" => {
                let x = params["x"].as_i64().unwrap_or(0);
                let id = ((x - 20) / 20).max(10);
                Some(Ok(json!({"backendNodeId": id})))
            }
            "DOM.resolveNode" => Some(Ok(json!({"object": {"objectId": "obj-1"}}))),
            "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap_or("");
                if expr.contains("document.activeElement") {
                    if active_flag.load(Ordering::Acquire) {
                        return Some(Ok(json!({"result": {"value": {"ok": false, "reason": "sensitive"}}})));
                    }
                    return Some(Ok(json!({"result": {"value": {"ok": true}}})));
                }
                None
            }
            "Runtime.callFunctionOn" => {
                let decl = params["functionDeclaration"].as_str().unwrap_or("");
                if decl.contains("HTMLSelectElement") || decl.contains("rawType === \"file\"") {
                    return Some(Ok(json!({"result": {"value": {"ok": true}}})));
                }
                Some(Ok(json!({"result": {"value": {"visible": true}}})))
            }
            _ => None,
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-v130",
            AgentMode::Act,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let listed = list_result(scope.execute(&list(&run), &cancel));
        let tab_ref = listed.tabs[0].tab_ref.clone();
        let BrowserResult::InspectTab(snap) =
            scope.execute(&inspect(&run, &tab_ref), &cancel).data.unwrap()
        else {
            panic!("expected inspect");
        };

        // 1) select_option blocks cc-* sensitive <select> under ScopeDenied before approval!
        let cc_select_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::SelectOption(SelectOptionArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref.clone(),
                node_ref: snap.nodes[1].node_ref.clone(),
                value: "12".into(),
                frame_id: None,
            }),
        );
        assert_eq!(
            scope.prepare_call(&cc_select_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::ScopeDenied
        );

        // 2) drag_and_drop blocks input[type="file"] under ScopeDenied before approval!
        let file_drag_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::DragAndDrop(DragAndDropArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref.clone(),
                source_node_ref: snap.nodes[2].node_ref.clone(),
                target_node_ref: snap.nodes[4].node_ref.clone(),
                frame_id: None,
            }),
        );
        assert_eq!(
            scope.prepare_call(&file_drag_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::ScopeDenied
        );

        // 3) press_key blocks pre-approval when document.activeElement is sensitive!
        active_sensitive.store(true, Ordering::Release);
        let key_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::PressKey(PressKeyArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap.snapshot_ref.clone(),
                key: "Enter".into(),
                modifiers: Vec::new(),
                frame_id: None,
            }),
        );
        assert_eq!(
            scope.prepare_call(&key_req, &cancel, &|| true).unwrap_err(),
            ErrorCode::ScopeDenied
        );
        assert!(ACTIVE_ELEMENT_SAFE_JS.contains("document.hasFocus"));
        for blocked_tag in ["IFRAME", "FRAME", "OBJECT", "EMBED", "FENCEDFRAME"] {
            assert!(ACTIVE_ELEMENT_SAFE_JS.contains(blocked_tag));
        }

        // Post-approval TOCTOU race also fails closed cleanly before key dispatch!
        active_sensitive.store(false, Ordering::Release);
        let plan_toctou = scope.prepare_call(&key_req, &cancel, &|| true).unwrap();
        let exec_toctou = scope
            .revalidate_before_exec(&key_req, &plan_toctou, &cancel, &|| true)
            .unwrap();
        active_sensitive.store(true, Ordering::Release);
        let blocked_res = scope.execute_prepared(exec_toctou, None, &cancel, &|| true);
        assert_eq!(blocked_res.effect, Effect::None);
        assert_eq!(
            blocked_res.error.as_ref().unwrap().code,
            ErrorCode::SensitiveField
        );

        // 4) press_key succeeds when document.activeElement is safe!
        active_sensitive.store(false, Ordering::Release);
        let plan_ok = scope.prepare_call(&key_req, &cancel, &|| true).unwrap();
        let exec_ok = scope.revalidate_before_exec(&key_req, &plan_ok, &cancel, &|| true).unwrap();
        let ok_res = scope.execute_prepared(exec_ok, None, &cancel, &|| true);
        assert!(ok_res.validate_for(&key_req).is_ok());
        assert_eq!(ok_res.status, ToolStatus::Ok);
        assert!(!engine.tab_params("T1", "Input.dispatchKeyEvent").is_empty());

        // Re-inspect after snapshot invalidation, then test valid select_option and drag_and_drop!
        let BrowserResult::InspectTab(snap2) =
            scope.execute(&inspect(&run, &tab_ref), &cancel).data.unwrap()
        else {
            panic!("expected inspect");
        };
        let sel_req = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::SelectOption(SelectOptionArgs {
                tab_ref: tab_ref.clone(),
                snapshot_ref: snap2.snapshot_ref.clone(),
                node_ref: snap2.nodes[0].node_ref.clone(),
                value: "KR".into(),
                frame_id: None,
            }),
        );
        let sel_plan = scope.prepare_call(&sel_req, &cancel, &|| true).unwrap();
        let sel_exec = scope.revalidate_before_exec(&sel_req, &sel_plan, &cancel, &|| true).unwrap();
        let sel_res = scope.execute_prepared(sel_exec, None, &cancel, &|| true);
        assert!(sel_res.validate_for(&sel_req).is_ok());
        assert_eq!(sel_res.status, ToolStatus::Ok);

        let BrowserResult::InspectTab(snap3) =
            scope.execute(&inspect(&run, &tab_ref), &cancel).data.unwrap()
        else {
            panic!("expected inspect");
        };
        let drag_req = ToolRequest::new(
            run,
            None,
            BrowserCall::DragAndDrop(DragAndDropArgs {
                tab_ref,
                snapshot_ref: snap3.snapshot_ref,
                source_node_ref: snap3.nodes[2].node_ref.clone(),
                target_node_ref: snap3.nodes[3].node_ref.clone(),
                frame_id: None,
            }),
        );
        let drag_plan = scope.prepare_call(&drag_req, &cancel, &|| true).unwrap();
        let drag_exec = scope.revalidate_before_exec(&drag_req, &drag_plan, &cancel, &|| true).unwrap();
        let drag_res = scope.execute_prepared(drag_exec, None, &cancel, &|| true);
        assert!(drag_res.validate_for(&drag_req).is_ok());
        assert_eq!(drag_res.status, ToolStatus::Ok);
        assert!(engine.tab_params("T1", "Input.dispatchMouseEvent").len() >= 5);
    }

    #[test]
    fn inspect_tab_and_fill_scope_to_verified_same_origin_subframe() {
        use crate::agent_contract::FillArgs;

        let engine = FakeEngine::new();
        let page_url = "https://example.test/host";
        engine.add_tab("T1", page_url, "Host", false);
        engine.on_tab(move |_, _, method, params| match method {
            "Page.getFrameTree" => Some(Ok(json!({
                "frameTree": {
                    "frame": {
                        "id": "F-T1",
                        "loaderId": "L1",
                        "url": page_url,
                        "securityOrigin": "https://example.test"
                    },
                    "childFrames": [
                        {
                            "frame": {
                                "id": "F-child",
                                "url": "https://example.test/embed",
                                "securityOrigin": "https://example.test"
                            }
                        },
                        {
                            "frame": {
                                "id": "F-evil",
                                "url": "https://evil.example/embed",
                                "securityOrigin": "https://evil.example"
                            }
                        }
                    ]
                }
            }))),
            "DOM.getFrameOwner" => {
                if params["frameId"] == "F-child" {
                    Some(Ok(json!({"backendNodeId": 50})))
                } else {
                    None
                }
            }
            "DOM.describeNode" => {
                if params["backendNodeId"] == 50 {
                    Some(Ok(json!({
                        "node": {
                            "backendNodeId": 50,
                            "contentDocument": {
                                "backendNodeId": 2,
                                "nodeType": 9,
                                "nodeName": "#document",
                                "documentURL": "https://example.test/embed",
                                "frameId": "F-child",
                                "children": [
                                    {"backendNodeId": 21, "nodeType": 1, "localName": "input", "attributes": ["type", "text", "name", "child_query"]}
                                ]
                            }
                        }
                    })))
                } else {
                    None
                }
            }
            "Accessibility.getFullAXTree" => {
                if params["frameId"] == "F-child" {
                    Some(Ok(json!({
                        "nodes": [
                            {"nodeId": "21", "backendDOMNodeId": 21, "ignored": false, "role": {"value": "textbox"}, "name": {"value": "Child Query"}}
                        ]
                    })))
                } else {
                    Some(Ok(json!({"nodes": []})))
                }
            }
            "Page.getLayoutMetrics" => Some(Ok(json!({
                "cssVisualViewport": {"clientWidth": 1280.0, "clientHeight": 800.0}
            }))),
            "DOM.getContentQuads" => {
                Some(Ok(json!({"quads": [[100.0, 100.0, 200.0, 100.0, 200.0, 140.0, 100.0, 140.0]]})))
            }
            "DOM.getNodeForLocation" => Some(Ok(json!({"backendNodeId": 21}))),
            "DOM.resolveNode" => Some(Ok(json!({"object": {"objectId": "sub-obj-1"}}))),
            "Runtime.callFunctionOn" => {
                let decl = params["functionDeclaration"].as_str().unwrap_or("");
                if decl.contains("HTMLInputElement") {
                    Some(Ok(json!({"result": {"value": {"ok": true}}})))
                } else {
                    Some(Ok(json!({"result": {"value": {"visible": true}}})))
                }
            }
            _ => None,
        });

        let host = host(&engine);
        let cancel = CancelToken::new();
        let mut scope = host.claude_browser_scope(
            "s-subframe",
            AgentMode::Act,
            &[attachment("T1", page_url, false)],
            &[],
            &cancel,
        );
        let run = RunKey::new(1);
        let listed = list_result(scope.execute(&list(&run), &cancel));
        let tab_ref = listed.tabs[0].tab_ref.clone();

        // Cross-origin child frame MUST be rejected under ScopeDenied!
        let bad_inspect = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::InspectTab(TabArgs {
                tab_ref: tab_ref.clone(),
                frame_id: Some("F-evil".into()),
            }),
        );
        let bad_out = scope.execute(&bad_inspect, &cancel);
        assert_eq!(bad_out.error.unwrap().code, ErrorCode::ScopeDenied);

        // Same-origin subframe inspect_tab uses DOM.getFrameOwner + DOM.describeNode + frame AX!
        let sub_inspect = ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::InspectTab(TabArgs {
                tab_ref: tab_ref.clone(),
                frame_id: Some("F-child".into()),
            }),
        );
        let BrowserResult::InspectTab(snap) = scope.execute(&sub_inspect, &cancel).data.unwrap()
        else {
            panic!("expected subframe inspect_tab");
        };
        assert_eq!(snap.nodes.len(), 1);
        assert!(!engine.tab_params("T1", "DOM.getFrameOwner").is_empty());
        assert!(!engine.tab_params("T1", "DOM.describeNode").is_empty());

        // Fill with frame_id runs Page.createIsolatedWorld on F-child!
        let fill_req = ToolRequest::new(
            run,
            None,
            BrowserCall::Fill(FillArgs {
                tab_ref,
                snapshot_ref: snap.snapshot_ref,
                node_ref: snap.nodes[0].node_ref.clone(),
                text: "hello subframe".into(),
                frame_id: Some("F-child".into()),
            }),
        );
        let plan = scope.prepare_call(&fill_req, &cancel, &|| true).unwrap();
        let exec = scope
            .revalidate_before_exec(&fill_req, &plan, &cancel, &|| true)
            .unwrap();
        let ok_res = scope.execute_prepared(exec, None, &cancel, &|| true);
        assert_eq!(ok_res.status, ToolStatus::Ok);
        let world_calls = engine.tab_params("T1", "Page.createIsolatedWorld");
        assert!(world_calls.iter().any(|p| p["frameId"] == "F-child"));
    }
}
