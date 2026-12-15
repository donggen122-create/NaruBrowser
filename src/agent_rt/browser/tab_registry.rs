use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::agent_contract::{
    check_http_url, is_opaque_ref, new_opaque_ref, BrowserCall, BrowserResult, BrowserScope,
    ErrorCode, FrameScope, InspectResult, ListTabsResult, NodeInfo, RefKind, RunKey, TabInfo,
    TabLocation, ToolError, ToolRequest, MAX_DOM_DEPTH, MAX_DOM_NODES, MAX_SNAPSHOT_CHARS,
    MAX_SNAPSHOT_NODES,
};

const MAX_TABS: usize = 32;
const MAX_LABEL_CHARS: usize = 1_024;
const MAX_TITLE_CHARS: usize = 512;

/// Browser state sampled by the host. The instance must change when a WebView
/// is recreated, and the document epoch must advance on navigation/renderer reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabState {
    pub actual_tab_id: u64,
    pub webview_instance: u64,
    pub document_epoch: u64,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub loading: bool,
}

/// Values from the host's fixed or verified same-origin frame CDP observation, never tool arguments.
pub struct Observation<'a> {
    pub frame_id: &'a str,
    pub document_url: Option<&'a str>,
    pub dom: &'a Value,
    pub ax: &'a Value,
}

/// Internal only. The host binds a one-time approval to this digest, then
/// obtains a fresh observation and compares the digest before native input.
pub struct ValidatedAction {
    pub approval_digest: String,
    pub tab: Option<TabState>,
    pub document_ref: Option<String>,
    pub target: Option<ValidatedTarget>,
    pub secondary_target: Option<ValidatedTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedTarget {
    pub backend_node_id: i32,
    pub role: String,
    pub name: String,
    pub editable: bool,
    pub focused: bool,
    pub destination: Option<String>,
    allowed_hits: HashSet<i32>,
}

impl ValidatedTarget {
    pub fn allows_hit(&self, backend_node_id: i32) -> bool {
        self.allowed_hits.contains(&backend_node_id)
    }
}

pub struct Registry {
    run: RunKey,
    scope: HashSet<u64>,
    tabs: Vec<TabRecord>,
}

struct TabRecord {
    state: TabState,
    reference: String,
    document: Option<Document>,
}

struct Document {
    reference: String,
    identity: Option<DocumentIdentity>,
    snapshot: Option<Snapshot>,
}

#[derive(PartialEq, Eq)]
struct DocumentIdentity {
    frame_id: String,
    root_backend_node_id: i32,
}

impl Document {
    fn new() -> Self {
        Self {
            reference: new_opaque_ref(RefKind::Document),
            identity: None,
            snapshot: None,
        }
    }
}

struct Snapshot {
    reference: String,
    nodes: HashMap<String, NodeRecord>,
    aliases: HashMap<String, String>,
}

struct NodeRecord {
    backend_node_id: i32,
    fingerprint: Option<String>,
    capability: Capability,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capability {
    Read,
    Click,
    Fill,
    Select,
    /// A password, one-time-code, payment or file field. It is listed with
    /// its role alone (no name, no value) so that a fill can be refused as
    /// `SensitiveField`; it carries no action.
    Sensitive,
}

struct ActionContext<'a> {
    tab: &'a TabRecord,
    document: &'a Document,
    snapshot: Option<&'a Snapshot>,
    node: Option<&'a NodeRecord>,
    secondary_node: Option<&'a NodeRecord>,
}

impl Registry {
    pub fn new(run: RunKey, scope: &BrowserScope) -> Result<Self, ToolError> {
        if scope.tab_ids.len() > MAX_TABS {
            return Err(error(ErrorCode::LimitReached));
        }
        Ok(Self {
            run,
            scope: scope.tab_ids.iter().copied().collect(),
            tabs: Vec::new(),
        })
    }

    /// Reconcile with a complete host inventory. A closed tab leaves the run's
    /// scope, even if the host later reuses its numeric ID.
    pub fn update_tabs(&mut self, tabs: &[TabState]) {
        for previous in &self.tabs {
            if !tabs
                .iter()
                .any(|tab| tab.actual_tab_id == previous.state.actual_tab_id)
            {
                self.scope.remove(&previous.state.actual_tab_id);
            }
        }
        let mut previous: HashMap<_, _> = self
            .tabs
            .drain(..)
            .map(|tab| (tab.state.actual_tab_id, tab))
            .collect();
        let mut seen = HashSet::new();
        for state in tabs {
            let id = state.actual_tab_id;
            if !self.scope.contains(&id) || !seen.insert(id) {
                continue;
            }
            let mut tab = previous
                .remove(&id)
                .filter(|tab| tab.state.webview_instance == state.webview_instance)
                .unwrap_or_else(|| TabRecord {
                    state: state.clone(),
                    reference: new_opaque_ref(RefKind::Tab),
                    document: None,
                });
            if tab.state.document_epoch != state.document_epoch
                || tab.state.url != state.url
                || state.loading
                || check_http_url(&state.url).is_err()
            {
                tab.document = None;
            }
            if tab.document.is_none() && !state.loading && check_http_url(&state.url).is_ok() {
                tab.document = Some(Document::new());
            }
            tab.state = state.clone();
            self.tabs.push(tab);
        }
    }

    /// Call only after creating a tab through this run's approved open action.
    pub fn allow_created_tab(&mut self, tab_id: u64) -> Result<(), ToolError> {
        if self.scope.len() == MAX_TABS && !self.scope.contains(&tab_id) {
            return Err(error(ErrorCode::LimitReached));
        }
        self.scope.insert(tab_id);
        Ok(())
    }

    pub fn list_tabs(&self) -> Result<ListTabsResult, ToolError> {
        let result = ListTabsResult {
            tabs: self
                .tabs
                .iter()
                .filter(|tab| check_http_url(&tab.state.url).is_ok())
                .map(|tab| TabInfo {
                    tab_ref: tab.reference.clone(),
                    title: clean_text(&tab.state.title, MAX_TITLE_CHARS).0,
                    url: tab.state.url.clone(),
                    document_ref: tab.document.as_ref().map(|doc| doc.reference.clone()),
                    loading: tab.state.loading,
                    active: tab.state.active,
                })
                .collect(),
        };
        BrowserResult::ListTabs(result.clone()).validate()?;
        Ok(result)
    }

    pub fn resolve_tab(&self, tab_ref: &str) -> Result<&TabState, ToolError> {
        Ok(&self.scoped_tab(tab_ref)?.state)
    }

    pub fn tab_location(&self, actual_tab_id: u64) -> Result<TabLocation, ToolError> {
        let tab = self
            .tabs
            .iter()
            .find(|tab| tab.state.actual_tab_id == actual_tab_id)
            .ok_or_else(|| error(ErrorCode::ScopeDenied))?;
        let document = ready_document(tab)?;
        Ok(TabLocation {
            tab_ref: tab.reference.clone(),
            document_ref: document.reference.clone(),
            url: tab.state.url.clone(),
        })
    }

    pub fn invalidate_document(&mut self, actual_tab_id: u64) {
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.state.actual_tab_id == actual_tab_id)
        {
            tab.document = None;
        }
    }

    pub fn invalidate_snapshot(&mut self, actual_tab_id: u64) {
        if let Some(document) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.state.actual_tab_id == actual_tab_id)
            .and_then(|tab| tab.document.as_mut())
        {
            document.snapshot = None;
        }
    }

    pub fn capture_snapshot(
        &mut self,
        tab_ref: &str,
        frame_id: &str,
        dom: &Value,
        ax: &Value,
    ) -> Result<InspectResult, ToolError> {
        self.capture_snapshot_for_url(tab_ref, frame_id, None, dom, ax)
    }

    pub fn capture_snapshot_for_url(
        &mut self,
        tab_ref: &str,
        frame_id: &str,
        frame_url: Option<&str>,
        dom: &Value,
        ax: &Value,
    ) -> Result<InspectResult, ToolError> {
        let index = self.tab_index(tab_ref)?;
        let tab = &mut self.tabs[index];
        ready_document(tab)?;
        let target_url = resolve_observation_url(&tab.state.url, frame_url)?;
        let document = tab
            .document
            .as_mut()
            .ok_or_else(|| error(ErrorCode::EngineError))?;
        document.snapshot = None;

        let dom = DomTree::parse(frame_id, dom, target_url)?;
        let ax = AxTree::parse(ax, &dom)?;
        let identity = dom.identity();
        if document
            .identity
            .as_ref()
            .is_some_and(|previous| *previous != identity)
        {
            *document = Document::new();
        }
        document.identity = Some(identity);

        let mut snapshot = Snapshot {
            reference: new_opaque_ref(RefKind::Snapshot),
            nodes: HashMap::new(),
            aliases: HashMap::new(),
        };
        let (title, title_truncated) = clean_text(&tab.state.title, MAX_TITLE_CHARS);
        let mut result = InspectResult {
            tab_ref: tab.reference.clone(),
            document_ref: document.reference.clone(),
            snapshot_ref: snapshot.reference.clone(),
            url: tab.state.url.clone(),
            title,
            scope: FrameScope::MainFrame,
            nodes: Vec::new(),
            truncated: dom.truncated || ax.truncated || title_truncated,
            omitted_frames: dom.omitted_frames,
        };
        if !dom.truncated && !ax.truncated {
            project_nodes(&dom, &ax, &mut result, &mut snapshot);
        }
        document.snapshot = Some(snapshot);
        Ok(result)
    }

    /// Resolves a compact snapshot-scoped alias (`@e1`, `@e2`, ...) or opaque `n_...` node ref
    /// within the currently active `snapshot_ref` on `tab_ref`, failing closed when stale.
    pub fn resolve_node_alias(
        &self,
        tab_ref: &str,
        snapshot_ref: &str,
        alias_or_ref: &str,
    ) -> Result<String, ToolError> {
        let tab = self.scoped_tab(tab_ref)?;
        let document = ready_document(tab)?;
        let snapshot = document
            .snapshot
            .as_ref()
            .filter(|s| s.reference == snapshot_ref)
            .ok_or_else(|| error(ErrorCode::StaleTarget))?;
        if let Some(mapped) = snapshot.aliases.get(alias_or_ref.trim()) {
            return Ok(mapped.clone());
        }
        if snapshot.nodes.contains_key(alias_or_ref) {
            return Ok(alias_or_ref.to_owned());
        }
        Err(error(ErrorCode::StaleTarget))
    }

    /// Resolve the run and opaque refs before requesting any live CDP data.
    pub fn action_tab(&self, request: &ToolRequest) -> Result<Option<&TabState>, ToolError> {
        Ok(self
            .action_context(request)?
            .map(|context| &context.tab.state))
    }

    pub fn validate_action(
        &self,
        request: &ToolRequest,
        fresh: Option<Observation<'_>>,
    ) -> Result<ValidatedAction, ToolError> {
        let context = self.action_context(request)?;
        let args_digest = request.call.args_digest()?;
        let Some(context) = context else {
            return Ok(ValidatedAction {
                approval_digest: digest(&json!([self.run, request.call_id, args_digest])),
                tab: None,
                document_ref: None,
                target: None,
                secondary_target: None,
            });
        };
        let ActionContext {
            tab,
            document,
            snapshot,
            node,
            secondary_node,
        } = context;
        let target = if let Some(node) = node {
            let fresh = fresh.as_ref().ok_or_else(|| error(ErrorCode::EngineError))?;
            Some(validate_target(
                &tab.state.url,
                document,
                node,
                Observation {
                    frame_id: fresh.frame_id,
                    document_url: fresh.document_url,
                    dom: fresh.dom,
                    ax: fresh.ax,
                },
            )?)
        } else {
            None
        };
        let secondary_target = if let Some(sec) = secondary_node {
            let fresh = fresh.ok_or_else(|| error(ErrorCode::EngineError))?;
            Some(validate_target(&tab.state.url, document, sec, fresh)?)
        } else {
            None
        };
        let approval_digest = digest(&json!([
            self.run,
            request.call_id,
            args_digest,
            tab.state.actual_tab_id,
            tab.state.webview_instance,
            tab.state.document_epoch,
            tab.state.url,
            document.reference,
            document
                .identity
                .as_ref()
                .map(|identity| (&identity.frame_id, identity.root_backend_node_id)),
            snapshot.map(|snapshot| &snapshot.reference),
            node.and_then(|node| node.fingerprint.as_ref()),
            secondary_node.and_then(|node| node.fingerprint.as_ref()),
        ]));
        Ok(ValidatedAction {
            approval_digest,
            tab: Some(tab.state.clone()),
            document_ref: Some(document.reference.clone()),
            target,
            secondary_target,
        })
    }

    fn tab_index(&self, reference: &str) -> Result<usize, ToolError> {
        if !is_opaque_ref(RefKind::Tab, reference) {
            return Err(error(ErrorCode::InvalidArguments));
        }
        self.tabs
            .iter()
            .position(|tab| tab.reference == reference)
            .ok_or_else(|| error(ErrorCode::ScopeDenied))
    }

    fn scoped_tab(&self, reference: &str) -> Result<&TabRecord, ToolError> {
        let tab = &self.tabs[self.tab_index(reference)?];
        if check_http_url(&tab.state.url).is_err() {
            return Err(error(ErrorCode::UnsupportedTarget));
        }
        Ok(tab)
    }

    fn action_context(
        &self,
        request: &ToolRequest,
    ) -> Result<Option<ActionContext<'_>>, ToolError> {
        request.validate()?;
        if request.run != self.run {
            return Err(error(ErrorCode::ScopeDenied));
        }
        enum NodeCheck {
            Exact(Capability),
            NonSensitive,
        }
        let (tab_ref, document_ref, snapshot_ref, target, secondary) = match &request.call {
            BrowserCall::OpenTab(_) => {
                if self.scope.len() == MAX_TABS {
                    return Err(error(ErrorCode::LimitReached));
                }
                return Ok(None);
            }
            BrowserCall::Navigate(args) => (&args.tab_ref, Some(&args.document_ref), None, None, None),
            BrowserCall::Scroll(args) => (&args.tab_ref, None, Some(&args.snapshot_ref), None, None),
            BrowserCall::PressKey(args) => (&args.tab_ref, None, Some(&args.snapshot_ref), None, None),
            BrowserCall::Click(args) => (
                &args.tab_ref,
                None,
                Some(&args.snapshot_ref),
                Some((&args.node_ref, NodeCheck::Exact(Capability::Click))),
                None,
            ),
            BrowserCall::Fill(args) => (
                &args.tab_ref,
                None,
                Some(&args.snapshot_ref),
                Some((&args.node_ref, NodeCheck::Exact(Capability::Fill))),
                None,
            ),
            BrowserCall::SelectOption(args) => (
                &args.tab_ref,
                None,
                Some(&args.snapshot_ref),
                Some((&args.node_ref, NodeCheck::Exact(Capability::Select))),
                None,
            ),
            BrowserCall::DragAndDrop(args) => (
                &args.tab_ref,
                None,
                Some(&args.snapshot_ref),
                Some((&args.source_node_ref, NodeCheck::NonSensitive)),
                Some((&args.target_node_ref, NodeCheck::NonSensitive)),
            ),
            BrowserCall::Repl(_) => return Err(error(ErrorCode::UnsupportedTool)),
            _ => return Err(error(ErrorCode::UnsupportedTool)),
        };
        let tab = self.scoped_tab(tab_ref)?;
        let document = ready_document(tab)?;
        if document_ref.is_some_and(|reference| *reference != document.reference) {
            return Err(error(ErrorCode::StaleTarget));
        }
        let snapshot = snapshot_ref
            .map(|reference| {
                document
                    .snapshot
                    .as_ref()
                    .filter(|snapshot| snapshot.reference == *reference)
                    .ok_or_else(|| error(ErrorCode::StaleTarget))
            })
            .transpose()?;
        let resolve_node = |(reference, check): (&String, NodeCheck)| -> Result<&NodeRecord, ToolError> {
            let node = snapshot
                .and_then(|snapshot| snapshot.nodes.get(reference))
                .ok_or_else(|| error(ErrorCode::StaleTarget))?;
            match check {
                NodeCheck::Exact(expected) => {
                    if node.capability != expected {
                        return Err(error(
                            if node.capability == Capability::Sensitive
                                && matches!(expected, Capability::Fill | Capability::Select)
                            {
                                ErrorCode::SensitiveField
                            } else {
                                ErrorCode::UnsupportedTarget
                            },
                        ));
                    }
                }
                NodeCheck::NonSensitive => {
                    if node.capability == Capability::Sensitive {
                        return Err(error(ErrorCode::SensitiveField));
                    }
                }
            }
            Ok(node)
        };
        let node = target.map(resolve_node).transpose()?;
        let secondary_node = secondary.map(resolve_node).transpose()?;
        Ok(Some(ActionContext {
            tab,
            document,
            snapshot,
            node,
            secondary_node,
        }))
    }
}

fn ready_document(tab: &TabRecord) -> Result<&Document, ToolError> {
    if check_http_url(&tab.state.url).is_err() {
        return Err(error(ErrorCode::UnsupportedTarget));
    }
    tab.document
        .as_ref()
        .ok_or_else(|| error(ErrorCode::PageBusy))
}

fn error(code: ErrorCode) -> ToolError {
    ToolError::new(code)
}

fn digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn clean_text(value: &str, limit: usize) -> (String, bool) {
    let mut chars = value
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace());
    let text = chars
        .by_ref()
        .take(limit)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    (text, chars.next().is_some())
}

fn backend_id(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok().filter(|id| *id > 0)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Privacy {
    Public,
    Field,
    Select,
    UnsupportedField,
    Sensitive,
}

struct DomNode<'a> {
    parent: Option<i32>,
    tag: &'a str,
    node_type: i64,
    attributes: HashMap<&'a str, &'a str>,
    privacy: Privacy,
    blocked: bool,
    contains_private: bool,
    disabled: bool,
    hidden: bool,
    foreign: bool,
}

impl<'a> DomNode<'a> {
    fn attr(&self, name: &str) -> Option<&'a str> {
        self.attributes.get(name).copied()
    }

    fn has(&self, name: &str) -> bool {
        self.attributes.contains_key(name)
    }

    fn attr_true(&self, name: &str) -> bool {
        self.attr(name)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    }

    fn click_semantics(&self) -> bool {
        self.tag.eq_ignore_ascii_case("button")
            || (self.tag.eq_ignore_ascii_case("a") && self.has("href"))
            || (self.tag.eq_ignore_ascii_case("input")
                && self.attr("type").is_some_and(click_input))
            || self.attr("role").is_some_and(click_role)
    }

    fn is_public(&self) -> bool {
        !self.blocked && !self.hidden && !self.foreign && self.privacy == Privacy::Public
    }
}

struct DomTree<'a> {
    frame_id: String,
    root_backend_node_id: i32,
    url: Url,
    base_url: Url,
    nodes: HashMap<i32, DomNode<'a>>,
    forms: HashMap<&'a str, Option<i32>>,
    truncated: bool,
    omitted_frames: u32,
}

impl<'a> DomTree<'a> {
    fn parse(frame_id: &str, response: &'a Value, url: &str) -> Result<Self, ToolError> {
        if frame_id.is_empty()
            || frame_id.len() > 256
            || !frame_id.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(error(ErrorCode::EngineError));
        }
        let root = &response["root"];
        if root["nodeType"].as_i64() != Some(9) {
            return Err(error(ErrorCode::EngineError));
        }
        if root["frameId"].as_str().is_some_and(|id| id != frame_id) {
            return Err(error(ErrorCode::StaleTarget));
        }
        let root_backend_node_id =
            backend_id(&root["backendNodeId"]).ok_or_else(|| error(ErrorCode::EngineError))?;
        let url = Url::parse(url).map_err(|_| error(ErrorCode::UnsupportedTarget))?;
        if root["documentURL"]
            .as_str()
            .is_some_and(|observed| Url::parse(observed).ok().as_ref() != Some(&url))
        {
            return Err(error(ErrorCode::StaleTarget));
        }
        let base_url = root["baseURL"]
            .as_str()
            .and_then(|value| Url::parse(value).ok())
            .unwrap_or_else(|| url.clone());
        let mut tree = Self {
            frame_id: frame_id.into(),
            root_backend_node_id,
            url,
            base_url,
            nodes: HashMap::new(),
            forms: HashMap::new(),
            truncated: false,
            omitted_frames: 0,
        };
        let mut stack = vec![(root, None, 0)];
        let mut order = Vec::new();
        while let Some((value, parent, depth)) = stack.pop() {
            let id =
                backend_id(&value["backendNodeId"]).ok_or_else(|| error(ErrorCode::EngineError))?;
            let node_type = value["nodeType"]
                .as_i64()
                .ok_or_else(|| error(ErrorCode::EngineError))?;
            let tag = value["localName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| value["nodeName"].as_str())
                .unwrap_or("");
            let attributes = attributes(value.get("attributes"))?;
            let privacy = classify_privacy(tag, &attributes);
            let ancestor = parent.and_then(|id| tree.nodes.get(&id));
            let blocked =
                ancestor.is_some_and(|node| node.blocked || node.privacy != Privacy::Public);
            let disabled = attributes.contains_key("disabled")
                || attr_is(&attributes, "aria-disabled", "true")
                || ancestor.is_some_and(|node| node.disabled);
            let hidden = attributes.contains_key("hidden")
                || attributes.contains_key("inert")
                || attr_is(&attributes, "aria-hidden", "true")
                || ancestor.is_some_and(|node| node.hidden);
            let foreign =
                is_tag(tag, &["svg", "math"]) || ancestor.is_some_and(|node| node.foreign);

            let frame_boundary = is_tag(tag, &["iframe", "frame", "fencedframe"])
                || (depth != 0
                    && (node_type == 9
                        || value.get("contentDocument").is_some()
                        || value["frameId"].as_str().is_some_and(|id| id != frame_id)));
            if frame_boundary {
                tree.omitted_frames += 1;
                continue;
            }
            let shadows = value["shadowRoots"].as_array().map_or(0, Vec::len);
            tree.omitted_frames = tree.omitted_frames.saturating_add(shadows as u32);

            let node = DomNode {
                parent,
                tag,
                node_type,
                attributes,
                privacy,
                blocked,
                disabled,
                hidden,
                foreign,
                contains_private: privacy != Privacy::Public,
            };
            if let Some(element_id) = node.attr("id").filter(|value| !value.is_empty()) {
                tree.forms
                    .entry(element_id)
                    .and_modify(|existing| *existing = None)
                    .or_insert_with(|| tag.eq_ignore_ascii_case("form").then_some(id));
            }
            if tree.nodes.insert(id, node).is_some() {
                return Err(error(ErrorCode::EngineError));
            }
            order.push(id);
            let children = value["children"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let expected_children = value["childNodeCount"].as_u64().unwrap_or(0);
            if (children.is_empty() && expected_children > 0)
                || (depth == MAX_DOM_DEPTH && !children.is_empty())
                || tree.nodes.len() + stack.len() + children.len() > MAX_DOM_NODES
            {
                tree.truncated = true;
                break;
            }
            stack.extend(
                children
                    .iter()
                    .rev()
                    .map(|child| (child, Some(id), depth + 1)),
            );
        }
        for id in order.into_iter().rev() {
            let node = &tree.nodes[&id];
            if let Some(parent) = node.parent.filter(|_| node.contains_private) {
                if let Some(parent_node) = tree.nodes.get_mut(&parent) {
                    parent_node.contains_private = true;
                }
            }
        }
        Ok(tree)
    }

    fn identity(&self) -> DocumentIdentity {
        DocumentIdentity {
            frame_id: self.frame_id.clone(),
            root_backend_node_id: self.root_backend_node_id,
        }
    }

    fn ancestors(&self, node: &DomNode<'a>) -> impl Iterator<Item = (i32, &DomNode<'a>)> {
        std::iter::successors(node.parent, move |parent| self.nodes[parent].parent)
            .map(move |parent| (parent, &self.nodes[&parent]))
    }

    fn form_owner(&self, node: &DomNode<'a>) -> Option<(i32, &DomNode<'a>)> {
        if let Some(form) = node.attr("form") {
            let id = self.forms.get(form).copied().flatten()?;
            return self.nodes.get(&id).map(|node| (id, node));
        }
        self.ancestors(node)
            .find(|(_, parent)| parent.tag.eq_ignore_ascii_case("form"))
    }

    fn allowed_hits(&self, backend_node_id: i32) -> HashSet<i32> {
        self.nodes
            .iter()
            .filter_map(|(&id, node)| {
                if id == backend_node_id {
                    return Some(id);
                }
                if !node.is_public() || node.disabled || node.click_semantics() {
                    return None;
                }
                for (ancestor_id, ancestor) in self.ancestors(node) {
                    if ancestor_id == backend_node_id {
                        return Some(id);
                    }
                    if !ancestor.is_public() || ancestor.disabled || ancestor.click_semantics() {
                        break;
                    }
                }
                None
            })
            .collect()
    }
}

fn attributes(value: Option<&Value>) -> Result<HashMap<&str, &str>, ToolError> {
    let mut result = HashMap::new();
    let Some(value) = value else {
        return Ok(result);
    };
    let fields = value
        .as_array()
        .ok_or_else(|| error(ErrorCode::EngineError))?;
    let (pairs, remainder) = fields.as_chunks::<2>();
    for pair in pairs {
        let name = pair[0]
            .as_str()
            .ok_or_else(|| error(ErrorCode::EngineError))?;
        let value = pair[1]
            .as_str()
            .ok_or_else(|| error(ErrorCode::EngineError))?;
        if matches!(
            name,
            "id" | "name"
                | "type"
                | "autocomplete"
                | "role"
                | "aria-label"
                | "aria-labelledby"
                | "aria-owns"
                | "aria-disabled"
                | "aria-readonly"
                | "aria-hidden"
                | "href"
                | "target"
                | "rel"
                | "download"
                | "ping"
                | "form"
                | "formaction"
                | "formmethod"
                | "formtarget"
                | "formenctype"
                | "formnovalidate"
                | "action"
                | "method"
                | "enctype"
                | "novalidate"
                | "placeholder"
                | "title"
                | "alt"
                | "contenteditable"
                | "disabled"
                | "readonly"
                | "hidden"
                | "inert"
                | "list"
        ) {
            result.insert(name, value);
        }
    }
    if !remainder.is_empty() {
        return Err(error(ErrorCode::EngineError));
    }
    Ok(result)
}

fn attr_is(attributes: &HashMap<&str, &str>, name: &str, expected: &str) -> bool {
    attributes
        .get(name)
        .is_some_and(|value| value.eq_ignore_ascii_case(expected))
}

fn is_tag(tag: &str, choices: &[&str]) -> bool {
    choices
        .iter()
        .any(|choice| tag.eq_ignore_ascii_case(choice))
}

fn click_input(input_type: &str) -> bool {
    is_tag(
        input_type,
        &["button", "submit", "reset", "checkbox", "radio"],
    )
}

fn click_role(role: &str) -> bool {
    is_tag(
        role,
        &[
            "button",
            "link",
            "checkbox",
            "radio",
            "switch",
            "tab",
            "menuitem",
            "menuitemcheckbox",
            "menuitemradio",
        ],
    )
}

fn editable_role(role: &str) -> bool {
    is_tag(
        role,
        &[
            "textbox",
            "searchbox",
            "combobox",
            "spinbutton",
            "slider",
            "TextFieldWithComboBox",
            "textField",
        ],
    )
}

fn classify_privacy(tag: &str, attrs: &HashMap<&str, &str>) -> Privacy {
    if tag.eq_ignore_ascii_case("input") {
        let input_type = attrs.get("type").copied().unwrap_or("text");
        if is_tag(input_type, &["password", "file", "hidden"])
            || attrs.get("autocomplete").is_some_and(|value| {
                value.split_ascii_whitespace().any(|hint| {
                    let hint = hint.to_ascii_lowercase();
                    hint.starts_with("cc-")
                        || matches!(
                            hint.as_str(),
                            "current-password" | "new-password" | "one-time-code"
                        )
                })
            })
            || ["name", "id", "aria-label", "placeholder"]
                .iter()
                .filter_map(|name| attrs.get(name))
                .any(|hint| sensitive_hint(hint))
        {
            return Privacy::Sensitive;
        }
        if click_input(input_type) {
            return Privacy::Public;
        }
        if is_tag(input_type, &["text", "search", "email", "url", "tel"]) {
            return Privacy::Field;
        }
        return Privacy::UnsupportedField;
    }
    if tag.eq_ignore_ascii_case("select") {
        if attrs.get("autocomplete").is_some_and(|value| {
            value.split_ascii_whitespace().any(|hint| {
                let hint = hint.to_ascii_lowercase();
                hint.starts_with("cc-")
                    || matches!(
                        hint.as_str(),
                        "current-password" | "new-password" | "one-time-code"
                    )
            })
        }) || ["name", "id", "aria-label", "placeholder"]
            .iter()
            .filter_map(|name| attrs.get(name))
            .any(|hint| sensitive_hint(hint))
        {
            return Privacy::Sensitive;
        }
        return Privacy::Select;
    }
    if attrs
        .get("contenteditable")
        .is_some_and(|value| !value.eq_ignore_ascii_case("false"))
        || attrs.get("role").is_some_and(|role| editable_role(role))
        || is_tag(tag, &["textarea", "option", "optgroup"])
    {
        return Privacy::UnsupportedField;
    }
    Privacy::Public
}

fn sensitive_hint(hint: &str) -> bool {
    let hint = hint.to_ascii_lowercase();
    let words: Vec<_> = hint
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().any(|word| {
        matches!(
            *word,
            "otp"
                | "totp"
                | "2fa"
                | "mfa"
                | "password"
                | "passcode"
                | "cvv"
                | "cvc"
                | "cardnumber"
                | "ccnumber"
                | "verificationcode"
                | "securitycode"
                | "pin"
                | "pincode"
        )
    }) || words.windows(2).any(|pair| {
        matches!(
            pair,
            [
                "card" | "cc",
                "number" | "expiry" | "expiration" | "cvc" | "cvv"
            ] | ["security" | "verification", "code"]
                | ["pin", "code" | "number"]
                | ["one", "time"]
        )
    }) || [
        "비밀번호",
        "암호",
        "인증번호",
        "보안코드",
        "핀번호",
        "카드번호",
        "주민등록번호",
        "계좌비밀번호",
        "계좌번호",
    ]
    .iter()
    .any(|keyword| hint.contains(keyword))
}
struct AxTree<'a> {
    nodes: &'a [Value],
    blocked: HashSet<&'a str>,
    truncated: bool,
}

impl<'a> AxTree<'a> {
    fn parse(response: &'a Value, dom: &DomTree<'_>) -> Result<Self, ToolError> {
        let nodes = response["nodes"]
            .as_array()
            .ok_or_else(|| error(ErrorCode::EngineError))?;
        if nodes.len() > MAX_DOM_NODES {
            return Ok(Self {
                nodes: &[],
                blocked: HashSet::new(),
                truncated: true,
            });
        }
        let mut by_id = HashMap::new();
        let mut children = HashMap::<&str, Vec<&str>>::new();
        let mut blocked = HashSet::new();
        let mut queue = VecDeque::new();
        for ax in nodes {
            let id = ax["nodeId"]
                .as_str()
                .ok_or_else(|| error(ErrorCode::EngineError))?;
            if by_id.insert(id, ax).is_some() {
                return Err(error(ErrorCode::EngineError));
            }
            if let Some(parent) = ax["parentId"].as_str() {
                children.entry(parent).or_default().push(id);
            }
            let dom_node = backend_id(&ax["backendDOMNodeId"]).and_then(|id| dom.nodes.get(&id));
            if dom_node.is_some_and(|node| node.blocked || node.privacy != Privacy::Public)
                || ax_editable(ax)
            {
                queue.push_back(id);
            }
        }
        // AX reparenting (e.g. aria-owns) can place text under an editable
        // control without making it a physical DOM descendant.
        while let Some(id) = queue.pop_front() {
            if let Some(ax) = by_id.get(id) {
                if !blocked.insert(id) {
                    continue;
                }
                if let Some(ids) = ax["childIds"].as_array() {
                    queue.extend(ids.iter().filter_map(Value::as_str));
                }
                if let Some(ids) = children.get(id) {
                    queue.extend(ids.iter().copied());
                }
            }
        }
        Ok(Self {
            nodes,
            blocked,
            truncated: false,
        })
    }

    fn visible_nodes<'b>(&'b self, frame_id: &'b str) -> impl Iterator<Item = &'a Value> + 'b {
        self.nodes.iter().filter(move |ax| {
            ax["ignored"].as_bool() == Some(false)
                && ax["frameId"].as_str().is_none_or(|id| id == frame_id)
                && !ax_flag(ax, "hidden")
                && !ax_flag(ax, "hiddenRoot")
                && !ax_flag(ax, "inert")
        })
    }

    fn blocks(&self, ax: &Value) -> bool {
        ax["nodeId"]
            .as_str()
            .is_some_and(|id| self.blocked.contains(id))
    }
}

fn ax_value<'a>(ax: &'a Value, key: &str) -> &'a str {
    ax[key]["value"].as_str().unwrap_or("")
}

fn ax_property<'a>(ax: &'a Value, key: &str) -> Option<&'a Value> {
    ax["properties"]
        .as_array()?
        .iter()
        .find(|property| property["name"].as_str() == Some(key))
        .map(|property| &property["value"]["value"])
}

fn ax_flag(ax: &Value, key: &str) -> bool {
    ax_property(ax, key)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn ax_editable(ax: &Value) -> bool {
    editable_role(ax_value(ax, "role"))
        || ax_property(ax, "editable").is_some_and(|value| {
            value.as_bool() == Some(true)
                || value.as_str().is_some_and(|v| v != "none" && v != "false")
        })
}

fn unsafe_related_nodes(value: &Value, dom: &DomTree<'_>) -> bool {
    value["relatedNodes"].as_array().is_some_and(|nodes| {
        nodes.iter().any(|node| {
            backend_id(&node["backendDOMNodeId"])
                .and_then(|id| dom.nodes.get(&id))
                .is_none_or(|node| !node.is_public() || node.contains_private)
        })
    })
}

fn safe_name<'a>(ax: &'a Value, node: &DomNode<'a>, dom: &DomTree<'_>) -> &'a str {
    let name = &ax["name"];
    let mut external_label = false;
    if unsafe_related_nodes(name, dom) {
        return "";
    }
    if let Some(sources) = name["sources"].as_array() {
        for source in sources {
            if source["superseded"].as_bool() == Some(true)
                || source["invalid"].as_bool() == Some(true)
            {
                continue;
            }
            let attribute = source["attribute"].as_str().unwrap_or("");
            if matches!(attribute, "value" | "aria-valuetext" | "aria-valuenow")
                || ["value", "attributeValue", "nativeSourceValue"]
                    .iter()
                    .any(|key| unsafe_related_nodes(&source[*key], dom))
            {
                return "";
            }
            external_label |= ["value", "attributeValue", "nativeSourceValue"]
                .iter()
                .any(|key| {
                    source[*key]["relatedNodes"]
                        .as_array()
                        .is_some_and(|nodes| !nodes.is_empty())
                });
        }
    }
    let value = ax_value(ax, "name");
    if !node.contains_private
        && !node.has("aria-owns")
        && (!node.has("aria-labelledby") || external_label)
    {
        return value;
    }
    if external_label
        || ["aria-label", "placeholder", "title", "alt"]
            .iter()
            .any(|key| node.attr(key) == Some(value))
    {
        return value;
    }
    ""
}

struct TargetClassification {
    capability: Capability,
    disabled: bool,
    readonly: bool,
    destination: Option<String>,
    fingerprint: Option<String>,
}

fn classify_target(
    dom: &DomTree<'_>,
    node: &DomNode<'_>,
    id: i32,
    ax: &Value,
    role: &str,
    name: &str,
) -> Result<TargetClassification, ToolError> {
    if node.blocked || node.privacy == Privacy::Sensitive {
        return Err(error(ErrorCode::SensitiveField));
    }
    let disabled = node.disabled || ax_flag(ax, "disabled");
    let readonly =
        node.has("readonly") || node.attr_true("aria-readonly") || ax_flag(ax, "readonly");
    let capability = match node.privacy {
        Privacy::Field
            if !disabled
                && !readonly
                && !node.has("list")
                && is_tag(role, &["textbox", "searchbox", "textField"]) =>
        {
            Capability::Fill
        }
        Privacy::Select if !disabled && !readonly => Capability::Select,
        Privacy::Field | Privacy::Select | Privacy::UnsupportedField => {
            return Err(error(ErrorCode::UnsupportedTarget))
        }
        Privacy::Public
            if !disabled
                && click_role(role)
                && node.click_semantics()
                && !dom
                    .ancestors(node)
                    .any(|(_, ancestor)| ancestor.click_semantics()) =>
        {
            Capability::Click
        }
        Privacy::Public => Capability::Read,
        Privacy::Sensitive => unreachable!(),
    };
    let mut classification = TargetClassification {
        capability,
        disabled,
        readonly,
        destination: None,
        fingerprint: None,
    };
    if capability == Capability::Read {
        return Ok(classification);
    }

    let form = if is_tag(node.tag, &["button", "input"]) {
        dom.form_owner(node)
    } else {
        None
    };
    if node.attr("form").is_some_and(|form_id| !form_id.is_empty()) && form.is_none() {
        return Err(error(ErrorCode::UnsupportedTarget));
    }
    let form_data = form.map(|(id, form)| {
        json!([
            id,
            form.attr("action"),
            form.attr("method"),
            form.attr("enctype"),
            form.attr("target"),
            form.has("novalidate")
        ])
    });
    let destination = action_destination(dom, node, form.map(|(_, form)| form), capability)?;
    let attributes = [
        "id",
        "name",
        "type",
        "autocomplete",
        "role",
        "aria-label",
        "aria-labelledby",
        "href",
        "target",
        "rel",
        "download",
        "ping",
        "form",
        "formaction",
        "formmethod",
        "formtarget",
        "formenctype",
        "formnovalidate",
    ]
    .map(|key| node.attr(key));
    let ancestors: Vec<_> = dom.ancestors(node).map(|(id, _)| id).collect();
    let fingerprint = digest(&json!([
        id,
        node.tag,
        attributes,
        role,
        name,
        classification.disabled,
        classification.readonly,
        dom.base_url.as_str(),
        ancestors,
        form_data,
        destination,
        ax_flag(ax, "required"),
        ax_property(ax, "checked"),
        ax_property(ax, "pressed"),
        ax_property(ax, "expanded"),
        ax_property(ax, "selected"),
    ]));
    classification.destination = destination;
    classification.fingerprint = Some(fingerprint);
    Ok(classification)
}

fn action_destination(
    dom: &DomTree<'_>,
    node: &DomNode<'_>,
    form: Option<&DomNode<'_>>,
    capability: Capability,
) -> Result<Option<String>, ToolError> {
    if capability != Capability::Click {
        return Ok(None);
    }
    let destination = if node.tag.eq_ignore_ascii_case("a") {
        node.attr("href")
    } else if form.is_some()
        && (node.tag.eq_ignore_ascii_case("input")
            && node
                .attr("type")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("submit"))
            || node.tag.eq_ignore_ascii_case("button")
                && node
                    .attr("type")
                    .is_none_or(|kind| !is_tag(kind, &["button", "reset"])))
    {
        let action = node
            .attr("formaction")
            .or_else(|| form.and_then(|form| form.attr("action")));
        Some(
            action
                .filter(|action| !action.is_empty())
                .unwrap_or(dom.url.as_str()),
        )
    } else {
        None
    };
    destination
        .map(|destination| {
            let url = dom
                .base_url
                .join(destination)
                .map_err(|_| error(ErrorCode::UnsupportedTarget))?;
            check_http_url(url.as_str()).map_err(|_| error(ErrorCode::UnsupportedTarget))?;
            Ok(url.into())
        })
        .transpose()
}

fn project_nodes(
    dom: &DomTree<'_>,
    ax: &AxTree<'_>,
    result: &mut InspectResult,
    snapshot: &mut Snapshot,
) {
    let mut chars = result.url.chars().count() + result.title.chars().count();
    let mut action_ids = HashSet::new();
    let frame_id = dom.frame_id.as_str();
    for value in ax.visible_nodes(frame_id) {
        let Some(id) = backend_id(&value["backendDOMNodeId"]) else {
            continue;
        };
        let Some(node) = dom.nodes.get(&id) else {
            continue;
        };
        // A sensitive field itself is listed, nameless and without any
        // action; what is inside or below a private node never is.
        let sensitive = node.node_type == 1 && node.privacy == Privacy::Sensitive;
        if node.blocked
            || node.hidden
            || node.foreign
            || (ax.blocks(value)
                && !matches!(node.privacy, Privacy::Field | Privacy::Select)
                && !sensitive)
        {
            continue;
        }
        let role = ax_value(value, "role");
        if role.is_empty() || role.chars().count() > 64 {
            continue;
        }
        let raw_name = safe_name(value, node, dom);
        let (name, name_truncated) = if sensitive {
            // Labels and placeholders of such a field can carry private hints.
            (String::new(), false)
        } else {
            clean_text(raw_name, MAX_LABEL_CHARS)
        };
        let (backend_node_id, capability, disabled, fingerprint) = if sensitive {
            if !action_ids.insert(id) {
                continue;
            }
            let disabled = node.disabled || ax_flag(value, "disabled");
            (id, Capability::Sensitive, disabled, None)
        } else if node.node_type == 1 {
            let Ok(target) = classify_target(dom, node, id, value, role, raw_name) else {
                continue;
            };
            if target.capability == Capability::Read && name.is_empty() {
                continue;
            }
            if target.capability != Capability::Read && (name_truncated || !action_ids.insert(id)) {
                result.truncated |= name_truncated;
                continue;
            }
            (id, target.capability, target.disabled, target.fingerprint)
        } else if node.node_type == 3 && is_tag(role, &["StaticText", "text"]) && !name.is_empty() {
            let Some(parent) = node.parent.filter(|id| dom.nodes[id].node_type == 1) else {
                continue;
            };
            (parent, Capability::Read, false, None)
        } else {
            continue;
        };

        chars += role.chars().count() + name.chars().count();
        if result.nodes.len() == MAX_SNAPSHOT_NODES || chars > MAX_SNAPSHOT_CHARS {
            result.truncated = true;
            break;
        }
        result.truncated |= name_truncated;
        let node_ref = new_opaque_ref(RefKind::Node);
        let alias = format!("@e{}", result.nodes.len() + 1);
        snapshot.aliases.insert(alias, node_ref.clone());
        snapshot.nodes.insert(
            node_ref.clone(),
            NodeRecord {
                backend_node_id,
                fingerprint,
                capability,
            },
        );
        result.nodes.push(NodeInfo {
            node_ref,
            role: role.into(),
            name,
            disabled,
            editable: capability == Capability::Fill,
        });
    }
}

/// Formats an [`InspectResult`] into a compact AX-Tree text representation with sequential
/// `@e1`..`@eN` short aliases alongside opaque `n_...` refs to save LLM prompt tokens.
pub fn format_compact_ax_tree(result: &InspectResult) -> String {
    let mut out = String::new();
    let title = result.title.replace(['\r', '\n'], " ");
    out.push_str(&format!(
        "[snapshot={}] {} ({})\n",
        result.snapshot_ref,
        title.trim(),
        result.url
    ));
    for (idx, node) in result.nodes.iter().enumerate() {
        let alias = format!("@e{}", idx + 1);
        let clean_name = node.name.replace(['\r', '\n'], " ");
        let mut flags = Vec::new();
        if node.editable {
            flags.push("editable");
        }
        if node.disabled {
            flags.push("disabled");
        }
        let flag_suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(","))
        };
        if clean_name.is_empty() {
            out.push_str(&format!(
                "{alias} [{}] (ref={}){flag_suffix}\n",
                node.role, node.node_ref
            ));
        } else {
            out.push_str(&format!(
                "{alias} [{}] {:?} (ref={}){flag_suffix}\n",
                node.role, clean_name, node.node_ref
            ));
        }
    }
    if result.truncated {
        out.push_str("[truncated]\n");
    }
    out
}

fn resolve_observation_url<'a>(
    tab_url: &'a str,
    frame_url: Option<&'a str>,
) -> Result<&'a str, ToolError> {
    let Some(candidate) = frame_url else {
        return Ok(tab_url);
    };
    check_http_url(candidate)?;
    let tab_parsed = Url::parse(tab_url).map_err(|_| error(ErrorCode::UnsupportedTarget))?;
    let cand_parsed = Url::parse(candidate).map_err(|_| error(ErrorCode::ScopeDenied))?;
    if !tab_parsed.origin().is_tuple() || tab_parsed.origin() != cand_parsed.origin() {
        return Err(error(ErrorCode::ScopeDenied));
    }
    Ok(candidate)
}

fn validate_target(
    url: &str,
    document: &Document,
    expected: &NodeRecord,
    fresh: Observation<'_>,
) -> Result<ValidatedTarget, ToolError> {
    let target_url = resolve_observation_url(url, fresh.document_url)?;
    let dom = DomTree::parse(fresh.frame_id, fresh.dom, target_url)?;
    if document.identity.as_ref() != Some(&dom.identity()) {
        return Err(error(ErrorCode::StaleTarget));
    }
    let ax = AxTree::parse(fresh.ax, &dom)?;
    if dom.truncated || ax.truncated {
        return Err(error(ErrorCode::LimitReached));
    }
    let id = expected.backend_node_id;
    let node = dom
        .nodes
        .get(&id)
        .ok_or_else(|| error(ErrorCode::TargetDetached))?;
    if node.node_type != 1 || node.hidden || node.foreign || node.blocked {
        return Err(error(ErrorCode::StaleTarget));
    }
    let mut candidates = ax.visible_nodes(fresh.frame_id).filter(|value| {
        backend_id(&value["backendDOMNodeId"]) == Some(id)
            && (!ax.blocks(value) || matches!(node.privacy, Privacy::Field | Privacy::Select))
    });
    let value = candidates
        .next()
        .ok_or_else(|| error(ErrorCode::StaleTarget))?;
    if candidates.next().is_some() {
        return Err(error(ErrorCode::StaleTarget));
    }
    let role = ax_value(value, "role");
    let name = safe_name(value, node, &dom);
    let target = classify_target(&dom, node, id, value, role, name)
        .map_err(|_| error(ErrorCode::StaleTarget))?;
    if target.capability != expected.capability || target.fingerprint != expected.fingerprint {
        return Err(error(ErrorCode::StaleTarget));
    }
    Ok(ValidatedTarget {
        backend_node_id: id,
        role: role.into(),
        name: clean_text(name, MAX_LABEL_CHARS).0,
        editable: target.capability == Capability::Fill,
        focused: ax_flag(value, "focused"),
        destination: target.destination,
        allowed_hits: dom.allowed_hits(id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_contract::{FillArgs, NavigateArgs, NodeArgs};

    const URL: &str = "https://example.test/path";
    const FRAME: &str = "main";

    fn tab(id: u64) -> TabState {
        TabState {
            actual_tab_id: id,
            webview_instance: 1,
            document_epoch: 1,
            url: URL.into(),
            title: "Example".into(),
            active: true,
            loading: false,
        }
    }

    fn registry() -> (Registry, RunKey, String) {
        let run = RunKey::new(1);
        let mut registry = Registry::new(run.clone(), &BrowserScope { tab_ids: vec![10] }).unwrap();
        registry.update_tabs(&[tab(10), tab(11)]);
        let tab_ref = registry.tab_location(10).unwrap().tab_ref;
        (registry, run, tab_ref)
    }

    fn dom(children: Vec<Value>) -> Value {
        json!({"root": {"backendNodeId": 1, "nodeType": 9, "nodeName": "#document",
            "documentURL": URL, "frameId": FRAME, "children": children}})
    }

    fn element(id: i32, tag: &str, attributes: &[&str], children: Vec<Value>) -> Value {
        json!({"backendNodeId": id, "nodeType": 1, "localName": tag,
            "attributes": attributes, "children": children})
    }

    fn text(id: i32) -> Value {
        json!({"backendNodeId": id, "nodeType": 3, "nodeName": "#text"})
    }

    fn ax_node(id: i32, role: &str, name: &str) -> Value {
        json!({"nodeId": id.to_string(), "backendDOMNodeId": id, "ignored": false,
            "role": {"value": role}, "name": {"value": name}})
    }

    fn observation<'a>(dom: &'a Value, ax: &'a Value) -> Option<Observation<'a>> {
        Some(Observation {
            frame_id: FRAME,
            document_url: None,
            dom,
            ax,
        })
    }

    fn click(run: &RunKey, snapshot: &InspectResult, index: usize) -> ToolRequest {
        ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Click(NodeArgs {
                tab_ref: snapshot.tab_ref.clone(),
                snapshot_ref: snapshot.snapshot_ref.clone(),
                node_ref: snapshot.nodes[index].node_ref.clone(),
                frame_id: None,
            }),
        )
    }

    fn fill(run: &RunKey, snapshot: &InspectResult, index: usize) -> ToolRequest {
        ToolRequest::new(
            run.clone(),
            None,
            BrowserCall::Fill(FillArgs {
                tab_ref: snapshot.tab_ref.clone(),
                snapshot_ref: snapshot.snapshot_ref.clone(),
                node_ref: snapshot.nodes[index].node_ref.clone(),
                text: "new search".into(),
                frame_id: None,
            }),
        )
    }

    fn code<T>(result: Result<T, ToolError>) -> ErrorCode {
        result.err().expect("expected tool error").code
    }

    #[test]
    fn stale_and_out_of_scope_tab_references_are_rejected() {
        let (mut registry, run, reference) = registry();
        assert_eq!(registry.list_tabs().unwrap().tabs.len(), 1);
        assert_eq!(code(registry.tab_location(11)), ErrorCode::ScopeDenied);
        assert_eq!(
            code(registry.resolve_tab(&new_opaque_ref(RefKind::Tab))),
            ErrorCode::ScopeDenied
        );

        let location = registry.tab_location(10).unwrap();
        let request = ToolRequest::new(
            run,
            None,
            BrowserCall::Navigate(NavigateArgs {
                tab_ref: reference.clone(),
                document_ref: location.document_ref,
                url: "https://example.test/other".into(),
            }),
        );
        assert!(registry.action_tab(&request).is_ok());

        let mut state = tab(10);
        state.url.push_str("#fragment");
        registry.update_tabs(&[state.clone()]);
        assert_eq!(code(registry.action_tab(&request)), ErrorCode::StaleTarget);
        assert_eq!(registry.tab_location(10).unwrap().tab_ref, reference);

        state.webview_instance += 1;
        registry.update_tabs(&[state.clone()]);
        assert_eq!(
            code(registry.resolve_tab(&reference)),
            ErrorCode::ScopeDenied
        );
        registry.update_tabs(&[]);
        registry.update_tabs(&[state]);
        assert_eq!(code(registry.tab_location(10)), ErrorCode::ScopeDenied);
    }

    #[test]
    fn newer_inspect_and_other_runs_cannot_use_old_refs() {
        let (mut registry, run, reference) = registry();
        let dom = dom(vec![element(2, "button", &[], vec![])]);
        let ax = json!({"nodes": [ax_node(2, "button", "Continue")]});
        let first = registry
            .capture_snapshot(&reference, FRAME, &dom, &ax)
            .unwrap();
        let request = click(&run, &first, 0);
        assert!(registry
            .validate_action(&request, observation(&dom, &ax))
            .is_ok());

        let mut other_run = request.clone();
        other_run.run = RunKey::new(run.run_epoch);
        assert_eq!(
            code(registry.action_tab(&other_run)),
            ErrorCode::ScopeDenied
        );

        let second = registry
            .capture_snapshot(&reference, FRAME, &dom, &ax)
            .unwrap();
        assert_ne!(first.snapshot_ref, second.snapshot_ref);
        assert_eq!(first.document_ref, second.document_ref);
        assert_eq!(code(registry.action_tab(&request)), ErrorCode::StaleTarget);
        let request = click(&run, &second, 0);
        registry.invalidate_snapshot(10);
        assert_eq!(code(registry.action_tab(&request)), ErrorCode::StaleTarget);
    }

    #[test]
    fn changed_href_and_identical_replacement_are_stale() {
        let (mut registry, run, reference) = registry();
        let original = dom(vec![element(2, "a", &["href", "/approved"], vec![])]);
        let ax = json!({"nodes": [ax_node(2, "link", "Open")]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        let request = click(&run, &snapshot, 0);
        let approval = registry
            .validate_action(&request, observation(&original, &ax))
            .unwrap();
        assert_eq!(
            approval.target.unwrap().destination.as_deref(),
            Some("https://example.test/approved")
        );

        let changed = dom(vec![element(2, "a", &["href", "/different"], vec![])]);
        assert_eq!(
            code(registry.validate_action(&request, observation(&changed, &ax))),
            ErrorCode::StaleTarget
        );

        let replacement = dom(vec![element(3, "a", &["href", "/approved"], vec![])]);
        let replacement_ax = json!({"nodes": [ax_node(3, "link", "Open")]});
        assert_eq!(
            code(registry.validate_action(&request, observation(&replacement, &replacement_ax))),
            ErrorCode::TargetDetached
        );
    }

    #[test]
    fn field_type_and_form_changes_invalidate_approval_but_focus_does_not() {
        let (mut registry, run, reference) = registry();
        let form = |method, input_type| {
            dom(vec![element(
                2,
                "form",
                &["action", "/search", "method", method],
                vec![element(
                    3,
                    "input",
                    &["type", input_type, "name", "q", "aria-label", "Search"],
                    vec![],
                )],
            )])
        };
        let original = form("get", "search");
        let input = ax_node(3, "searchbox", "Search");
        let ax = json!({"nodes": [input.clone()]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        let request = fill(&run, &snapshot, 0);
        let approval = registry
            .validate_action(&request, observation(&original, &ax))
            .unwrap();
        assert!(!approval.target.as_ref().unwrap().focused);
        let mut focused = input;
        focused["properties"] = json!([{"name": "focused", "value": {"value": true}}]);
        let focused_ax = json!({"nodes": [focused]});
        let focused = registry
            .validate_action(&request, observation(&original, &focused_ax))
            .unwrap();
        assert!(focused.target.as_ref().unwrap().focused);
        assert_eq!(approval.approval_digest, focused.approval_digest);

        for changed in [
            form("post", "search"),
            form("get", "password"),
            form("get", "text"),
        ] {
            assert_eq!(
                code(registry.validate_action(&request, observation(&changed, &ax))),
                ErrorCode::StaleTarget
            );
        }
        let mut changed = request.clone();
        let BrowserCall::Fill(args) = &mut changed.call else {
            unreachable!()
        };
        args.text = "other text".into();
        let changed = registry
            .validate_action(&changed, observation(&original, &ax))
            .unwrap();
        assert_ne!(approval.approval_digest, changed.approval_digest);
    }

    #[test]
    fn snapshot_drops_field_values_and_unsafe_dom_or_ax_descendants() {
        let (mut registry, _, reference) = registry();
        let original = dom(vec![
            element(
                2,
                "input",
                &["aria-label", "Search", "value", "stored-value"],
                vec![],
            ),
            element(
                3,
                "input",
                &["type", "password", "value", "password-value"],
                vec![],
            ),
            element(
                4,
                "input",
                &["autocomplete", "section-a one-time-code"],
                vec![],
            ),
            element(5, "input", &["autocomplete", "cc-number"], vec![]),
            element(6, "input", &["type", "file"], vec![]),
            element(7, "textarea", &[], vec![text(8)]),
            element(9, "div", &["contenteditable", "true"], vec![text(10)]),
            element(11, "p", &[], vec![text(12), text(13)]),
            element(14, "button", &["aria-labelledby", "secret"], vec![]),
        ]);
        let mut input = ax_node(2, "textbox", "Search");
        input["value"] = json!({"value": "value-text"});
        input["properties"] = json!([{"name": "valuetext", "value": {"value": "value-text"}}]);
        input["childIds"] = json!(["12"]);
        let mut button = ax_node(14, "button", "secret-related-label");
        button["name"]["sources"] = json!([{"attribute": "aria-labelledby",
            "attributeValue": {"relatedNodes": [{"backendDOMNodeId": 7}]}}]);
        let ax = json!({"nodes": [
            input, ax_node(3, "textbox", "password-label"), ax_node(4, "textbox", "otp"),
            ax_node(5, "textbox", "card"), ax_node(6, "button", "file"), ax_node(7, "textbox", "textarea"),
            ax_node(8, "StaticText", "textarea-value"), ax_node(9, "generic", "editable"),
            ax_node(10, "StaticText", "editable-text"), ax_node(12, "StaticText", "ax-owned-text"),
            ax_node(13, "StaticText", "ordinary text"), button,
        ]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        assert_eq!(
            snapshot
                .nodes
                .iter()
                .map(|node| (node.name.as_str(), node.editable))
                .collect::<Vec<_>>(),
            vec![
                ("Search", true),
                // The password, one-time-code, card and file fields: a role
                // without a name, a value or an action.
                ("", false),
                ("", false),
                ("", false),
                ("", false),
                ("ordinary text", false),
                ("", false)
            ]
        );
        let encoded = serde_json::to_string(&snapshot).unwrap();
        assert!(!encoded.contains("backend"));
        assert!(!encoded.contains("stored-value"));
        assert!(!encoded.contains("value-text"));
        for hidden in ["password", "otp", "card", "file"] {
            assert!(!encoded.contains(hidden), "{hidden}");
        }
    }

    #[test]
    fn a_sensitive_field_is_listed_only_to_refuse_its_fill() {
        let (mut registry, run, reference) = registry();
        let original = dom(vec![
            element(2, "input", &["aria-label", "Search"], vec![]),
            element(
                3,
                "input",
                &["type", "password", "aria-label", "Password"],
                vec![],
            ),
        ]);
        let ax =
            json!({"nodes": [ax_node(2, "textbox", "Search"), ax_node(3, "textbox", "Password")]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        assert_eq!(snapshot.nodes.len(), 2);
        assert!(snapshot.nodes[0].editable);
        let secret = &snapshot.nodes[1];
        assert_eq!(
            (secret.role.as_str(), secret.name.as_str(), secret.editable),
            ("textbox", "", false)
        );
        // Refused from the references alone: no live data is needed.
        let request = fill(&run, &snapshot, 1);
        assert_eq!(
            code(registry.action_tab(&request)),
            ErrorCode::SensitiveField
        );
        assert_eq!(
            code(registry.validate_action(&request, observation(&original, &ax))),
            ErrorCode::SensitiveField
        );
        assert_eq!(
            code(registry.action_tab(&click(&run, &snapshot, 1))),
            ErrorCode::UnsupportedTarget
        );
        // A field that turned sensitive after the snapshot is stale.
        let request = fill(&run, &snapshot, 0);
        let changed = dom(vec![
            element(
                2,
                "input",
                &["aria-label", "Search", "type", "password"],
                vec![],
            ),
            element(
                3,
                "input",
                &["type", "password", "aria-label", "Password"],
                vec![],
            ),
        ]);
        assert_eq!(
            code(registry.validate_action(&request, observation(&changed, &ax))),
            ErrorCode::StaleTarget
        );
    }

    #[test]
    fn iframe_shadow_and_fabricated_backend_ids_stay_out_of_main_frame() {
        let (mut registry, run, reference) = registry();
        let mut frame = element(3, "iframe", &[], vec![]);
        frame["contentDocument"] = dom(vec![element(4, "button", &[], vec![])])["root"].clone();
        let mut host = element(5, "div", &[], vec![]);
        host["shadowRoots"] = json!([{"backendNodeId": 6, "nodeType": 11,
            "children": [element(7, "button", &[], vec![])]}]);
        let original = dom(vec![
            element(
                2,
                "button",
                &["data-naru-id", "888"],
                vec![element(9, "span", &[], vec![])],
            ),
            frame,
            host,
        ]);
        let ax = json!({"nodes": [
            ax_node(2, "button", "Main"), ax_node(4, "button", "Frame"),
            ax_node(7, "button", "Shadow"), ax_node(888, "button", "Fabricated"),
        ]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        assert_eq!(snapshot.omitted_frames, 2);
        assert_eq!(snapshot.nodes.len(), 1);
        let request = click(&run, &snapshot, 0);
        let validation = registry
            .validate_action(&request, observation(&original, &ax))
            .unwrap();
        let target = validation.target.unwrap();
        assert!(target.allows_hit(2));
        assert!(target.allows_hit(9));
        assert!(!target.allows_hit(4));
        assert!(!target.allows_hit(888));
    }

    #[test]
    fn bounds_invalidate_action_membership_and_truncate_read_projection() {
        let (mut registry, _, reference) = registry();
        let original = dom((2..=MAX_SNAPSHOT_NODES as i32 + 4)
            .map(|id| element(id, "button", &[], vec![]))
            .collect());
        let ax = json!({"nodes": (2..=MAX_SNAPSHOT_NODES as i32 + 4)
            .map(|id| ax_node(id, "button", "Continue")).collect::<Vec<_>>()});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        assert_eq!(snapshot.nodes.len(), MAX_SNAPSHOT_NODES);
        assert!(snapshot.truncated);

        let mut incomplete = original;
        incomplete["root"]["children"] = json!([]);
        incomplete["root"]["childNodeCount"] = json!(1);
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &incomplete, &ax)
            .unwrap();
        assert!(snapshot.truncated);
        assert!(snapshot.nodes.is_empty());
    }

    #[test]
    fn korean_sensitive_field_labels_are_masked_and_blocked_for_fill() {
        let (mut registry, run, reference) = registry();
        let original = dom(vec![
            element(
                2,
                "input",
                &["type", "text", "aria-label", "인증번호"],
                vec![],
            ),
            element(
                3,
                "input",
                &["type", "text", "placeholder", "비밀번호 입력"],
                vec![],
            ),
            element(
                4,
                "input",
                &["type", "text", "aria-label", "핀번호 6자리"],
                vec![],
            ),
            element(
                5,
                "input",
                &["type", "text", "placeholder", "출금 계좌번호"],
                vec![],
            ),
        ]);
        let ax = json!({"nodes": [
            ax_node(2, "textbox", "인증번호"),
            ax_node(3, "textbox", "비밀번호 입력"),
            ax_node(4, "textbox", "핀번호 6자리"),
            ax_node(5, "textbox", "출금 계좌번호"),
        ]});
        let snapshot = registry
            .capture_snapshot(&reference, FRAME, &original, &ax)
            .unwrap();
        assert_eq!(snapshot.nodes.len(), 4);
        for index in 0..4 {
            assert!(snapshot.nodes[index].name.is_empty());
            let err = code(registry.validate_action(&fill(&run, &snapshot, index), observation(&original, &ax)));
            assert_eq!(err, ErrorCode::SensitiveField);
        }
    }

    #[test]
    fn capture_snapshot_for_url_rejects_cross_origin_and_accepts_same_origin_subframe() {
        let (mut registry, _, reference) = registry();
        let child_dom = json!({
            "root": {
                "backendNodeId": 2,
                "nodeType": 9,
                "nodeName": "#document",
                "documentURL": "https://example.test/embed",
                "frameId": "F-child",
                "children": [element(20, "input", &["type", "text", "name", "q"], vec![])]
            }
        });
        let child_ax = json!({"nodes": [ax_node(20, "textbox", "Search")]});

        // Cross-origin frame URL fails closed under ScopeDenied.
        assert_eq!(
            code(registry.capture_snapshot_for_url(
                &reference,
                "F-child",
                Some("https://evil.example/embed"),
                &child_dom,
                &child_ax,
            )),
            ErrorCode::ScopeDenied
        );

        // Same-origin subframe URL succeeds.
        let snap = registry
            .capture_snapshot_for_url(
                &reference,
                "F-child",
                Some("https://example.test/embed"),
                &child_dom,
                &child_ax,
            )
            .unwrap();
        assert_eq!(snap.nodes.len(), 1);
    }

    #[test]
    fn compact_ax_tree_and_snapshot_scoped_aliases_resolve_and_invalidate() {
        let (mut registry, _, reference) = registry();
        let dom_doc = dom(vec![
            element(2, "button", &["type", "button"], vec![]),
            element(3, "input", &["type", "text", "aria-label", "Search"], vec![]),
        ]);
        let ax = json!({"nodes": [
            ax_node(2, "button", "Submit Query"),
            ax_node(3, "textbox", "Search"),
        ]});
        let snap1 = registry
            .capture_snapshot(&reference, FRAME, &dom_doc, &ax)
            .unwrap();
        assert_eq!(snap1.nodes.len(), 2);

        let compact = format_compact_ax_tree(&snap1);
        assert!(compact.contains("@e1 [button] \"Submit Query\""));
        assert!(compact.contains("@e2 [textbox] \"Search\""));
        assert!(compact.contains("[editable]"));

        assert_eq!(
            registry
                .resolve_node_alias(&reference, &snap1.snapshot_ref, "@e1")
                .unwrap(),
            snap1.nodes[0].node_ref
        );
        assert_eq!(
            registry
                .resolve_node_alias(&reference, &snap1.snapshot_ref, "@e2")
                .unwrap(),
            snap1.nodes[1].node_ref
        );
        assert_eq!(
            code(registry.resolve_node_alias(&reference, &snap1.snapshot_ref, "@e99")),
            ErrorCode::StaleTarget
        );

        // Invalidation clears snapshot -> @e1 fails closed with StaleTarget.
        registry.invalidate_snapshot(10);
        assert_eq!(
            code(registry.resolve_node_alias(&reference, &snap1.snapshot_ref, "@e1")),
            ErrorCode::StaleTarget
        );
    }
}
