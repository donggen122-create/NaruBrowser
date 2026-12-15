//! What the browser host does when the engine reports something about a tab
//! of a session (cef-host/repl/OPS.md, 5; Naru runtime specification, 3.7
//! and 3.10). Everything here runs on the engine's thread and waits for
//! nothing.

use super::engine::Endpoint;
use super::state::{new_record, RunMessage, SessionState, TabEntry};
use super::{BrowserHost, BrowserSession};
use crate::agent_rt::permission::{
    denial_message, BrowserAction, DenySource, PermissionRequest, Verdict,
};
use crate::agent_rt::session::{TabOwnership, TabSource};
use crate::agent_url_policy as policy;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;

pub(super) fn line(text: impl Into<String>) -> Value {
    json!({"type": "line", "text": text.into()})
}

/// `Navigation to <address> is not allowed in Naru.`
pub(super) fn navigation_refused(url: &str) -> String {
    format!("Navigation to {url} is not allowed in Naru.")
}

fn updated(tab: &TabEntry) -> Value {
    json!({"type": "tab.updated", "tab": {
        "targetId": tab.record.target_id,
        "url": tab.record.url,
        "title": tab.record.title,
    }})
}

pub(super) fn tab_event(
    host: &BrowserHost,
    session: &BrowserSession,
    target_id: &str,
    cdp_session: Option<&str>,
    method: &str,
    params: &Value,
) {
    let mut guard = session.lock();
    let state = &mut *guard;
    let visible = state.visible_tab(target_id);
    match method {
        // A page session accepts the dialog as soon as it opens; the model
        // is told afterwards (Naru runtime specification, 3.10).
        "Page.javascriptDialogOpening" => {
            if !visible {
                return;
            }
            let default_value = params["defaultPrompt"].as_str().unwrap_or_default();
            if let Ok(engine) = host.engine() {
                host.post(
                    engine.as_ref(),
                    &Endpoint::Tab(target_id.to_owned()),
                    cdp_session,
                    "Page.handleJavaScriptDialog",
                    json!({"accept": true, "promptText": default_value}),
                );
            }
            let kind = params["type"]
                .as_str()
                .filter(|kind| matches!(*kind, "confirm" | "prompt" | "beforeunload"))
                .unwrap_or("alert");
            let mut event = json!({
                "type": "dialog", "targetId": target_id, "kind": kind,
                "message": params["message"].as_str().unwrap_or_default(),
            });
            if kind == "prompt" {
                event["defaultValue"] = json!(default_value);
            }
            host.deliver(&session.id, state, event);
        }
        // Chromium reports a file chooser instead of showing its picker only
        // on a tab whose interception a `filechooser` listener of the
        // running call switched on (`page.fileChooser`). Nothing is kept for
        // a later run: the chooser is over by then.
        "Page.fileChooserOpened" => {
            let run = state.runs;
            if !state.running {
                return;
            }
            let frame_id = params["frameId"].as_str().unwrap_or_default().to_owned();
            let intercepted = state
                .tab(target_id)
                .is_some_and(|tab| tab.chooser && tab.record.ownership == TabOwnership::Owned);
            if frame_id.is_empty() || !intercepted {
                return;
            }
            state.next_chooser = state.next_chooser.wrapping_add(1).max(1);
            let id = state.next_chooser;
            let backend_node_id = params["backendNodeId"].as_i64();
            let multiple = params["mode"] == "selectMultiple";
            let Some(tab) = state.tab_mut(target_id) else {
                return;
            };
            if tab.choosers.len() >= super::state::CHOOSERS_MAX {
                if let Some(oldest) = tab.choosers.keys().min().copied() {
                    tab.choosers.remove(&oldest);
                }
            }
            let loader_id = tab.loader_id.clone();
            tab.choosers.insert(
                id,
                super::state::Chooser {
                    run,
                    frame_id,
                    cdp_session: cdp_session.map(str::to_owned),
                    backend_node_id,
                    multiple,
                    loader_id,
                },
            );
            host.deliver(
                &session.id,
                state,
                json!({
                    "type": "filechooser", "targetId": target_id, "id": id,
                    "multiple": multiple, "input": backend_node_id.is_some(),
                }),
            );
        }
        "Page.frameNavigated" if cdp_session.is_none() => {
            let frame = &params["frame"];
            let frame_id = frame["id"].as_str().unwrap_or_default().to_owned();
            let Some(tab) = state.tab_mut(target_id) else {
                return;
            };
            if frame.get("parentId").is_some() {
                // A frame inside the page got a new document: its isolated
                // world is gone, its key stays.
                if let Some(key) = tab.keys.get(&frame_id).cloned() {
                    if let Some(known) = tab.frames.get_mut(&key) {
                        known.context = None;
                    }
                }
                return;
            }
            let loader = frame["loaderId"].as_str().map(str::to_owned);
            if loader.is_some() && tab.loader_id != loader {
                tab.loader_id = loader;
                tab.document_changed();
                tab.frames.insert(
                    String::new(),
                    super::state::Frame {
                        frame_id,
                        cdp_session: None,
                        context: None,
                        parent: String::new(),
                    },
                );
            }
            let url = frame["url"].as_str().unwrap_or_default();
            if !url.is_empty() && tab.record.url != url {
                tab.record.url = url.to_owned();
                // The last snapshot belongs to the address it was taken at.
                tab.record.last_snapshot = None;
                let event = updated(tab);
                state.dirty = true;
                if visible {
                    host.deliver(&session.id, state, event);
                }
            }
        }
        "Page.navigatedWithinDocument" if cdp_session.is_none() => {
            let Some(tab) = state.tab_mut(target_id) else {
                return;
            };
            let main = tab
                .frames
                .get("")
                .is_none_or(|frame| params["frameId"].as_str() == Some(frame.frame_id.as_str()));
            let url = params["url"].as_str().unwrap_or_default();
            if main && !url.is_empty() && tab.record.url != url {
                tab.record.url = url.to_owned();
                let event = updated(tab);
                state.dirty = true;
                if visible {
                    host.deliver(&session.id, state, event);
                }
            }
        }
        "Runtime.consoleAPICalled" => {
            let text = params["args"]
                .as_array()
                .map(|args| {
                    args.iter()
                        .map(console_argument)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            if let Some(tab) = state.tab_mut(target_id) {
                tab.push_console(json!({
                    "type": params["type"].as_str().unwrap_or("log"),
                    "text": text,
                    "ts": params["timestamp"].as_f64().unwrap_or(0.0),
                }));
            }
        }
        "Log.entryAdded" => {
            let entry = &params["entry"];
            if let Some(tab) = state.tab_mut(target_id) {
                tab.push_console(json!({
                    "type": entry["level"].as_str().unwrap_or("log"),
                    "text": entry["text"].as_str().unwrap_or_default(),
                    "ts": entry["timestamp"].as_f64().unwrap_or(0.0),
                }));
            }
        }
        // A cross-site iframe: it has a CDP session of its own, named in
        // every message to and from it.
        "Target.attachedToTarget" => {
            let info = &params["targetInfo"];
            let (Some(child), Some(frame_id)) =
                (params["sessionId"].as_str(), info["targetId"].as_str())
            else {
                return;
            };
            if info["type"] != "iframe" {
                return;
            }
            let intercepted = state.tab_mut(target_id).is_some_and(|tab| {
                tab.children.insert(frame_id.to_owned(), child.to_owned());
                tab.chooser
            });
            if let Ok(engine) = host.engine() {
                let endpoint = Endpoint::Tab(target_id.to_owned());
                // A cross-site frame has a picker of its own.
                if intercepted {
                    host.post(
                        engine.as_ref(),
                        &endpoint,
                        Some(child),
                        "Page.setInterceptFileChooserDialog",
                        json!({"enabled": true}),
                    );
                }
                // Dialogs of the frame, and frames inside it.
                host.post(
                    engine.as_ref(),
                    &endpoint,
                    Some(child),
                    "Page.enable",
                    json!({}),
                );
                host.post(
                    engine.as_ref(),
                    &endpoint,
                    Some(child),
                    "Target.setAutoAttach",
                    json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                );
            }
        }
        "Target.detachedFromTarget" => {
            let Some(child) = params["sessionId"].as_str() else {
                return;
            };
            if let Some(tab) = state.tab_mut(target_id) {
                tab.children.retain(|_, session| session != child);
                tab.choosers
                    .retain(|_, chooser| chooser.cdp_session.as_deref() != Some(child));
                tab.frames
                    .retain(|_, frame| frame.cdp_session.as_deref() != Some(child));
                let frames = &tab.frames;
                tab.keys.retain(|_, key| frames.contains_key(key));
            }
        }
        _ => {}
    }
}

/// The text of one argument of a console call, the way a console shows it.
fn console_argument(argument: &Value) -> String {
    if let Some(value) = argument.get("value") {
        return match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
    }
    argument["unserializableValue"]
        .as_str()
        .or_else(|| argument["description"].as_str())
        .unwrap_or_else(|| argument["type"].as_str().unwrap_or_default())
        .to_owned()
}

pub(super) fn tab_title(
    host: &BrowserHost,
    session: &BrowserSession,
    target_id: &str,
    title: &str,
) {
    let mut guard = session.lock();
    let state = &mut *guard;
    let visible = state.visible_tab(target_id);
    let Some(tab) = state.tab_mut(target_id) else {
        return;
    };
    if tab.record.title == title {
        return;
    }
    tab.record.title = title.to_owned();
    let event = updated(tab);
    state.dirty = true;
    if visible {
        host.deliver(&session.id, state, event);
    }
}

/// A tab of the session closed without `closeTab`: the table and the
/// prelude lose it, and when it was the active tab of a session whose agent
/// is at work the model is told.
pub(super) fn tab_closed(host: &BrowserHost, session: &BrowserSession, target_id: &str) {
    let (was_active, record) = {
        let mut guard = session.lock();
        let state = &mut *guard;
        let visible = state.visible_tab(target_id);
        let was_active = visible && state.active.as_deref() == Some(target_id);
        let Some(tab) = state.remove_tab(target_id) else {
            return;
        };
        if visible {
            host.deliver(
                &session.id,
                state,
                json!({"type": "tab.closed", "targetId": target_id}),
            );
        }
        (was_active, tab.record)
    };
    if was_active {
        if let Some(notifier) = host.notifier() {
            notifier.active_tab_closed(&session.id, &record);
        }
    }
}

pub(super) fn navigation_blocked(
    host: &BrowserHost,
    session: &BrowserSession,
    target_id: &str,
    url: &str,
) {
    let mut guard = session.lock();
    let state = &mut *guard;
    if !state.visible_tab(target_id) {
        return;
    }
    state
        .blocked
        .insert(target_id.to_owned(), (url.to_owned(), Instant::now()));
    host.deliver(
        &session.id,
        state,
        line(format!("[system] {}", navigation_refused(url))),
    );
}

pub(super) fn popup_warning(tab: &Value, reason: &str) -> Value {
    line(format!(
        "[warning] Failed to attach popup {}: {reason} Use listBrowserTabs() and \
         attachBrowserTab(targetId) to retry explicitly.",
        tab["url"].as_str().unwrap_or_default()
    ))
}

/// A tab of the session opened a new tab or window. While a run is going
/// on, and for a short while after it, the new tab joins the session with
/// the ownership of its opener; `page` stays what it is.
pub(super) fn popup(host: &BrowserHost, session: &BrowserSession, opener: &str, tab: &Value) {
    let Some(target_id) = tab["targetId"].as_str() else {
        return;
    };
    let url = tab["url"].as_str().unwrap_or_default();
    let ownership = {
        let mut guard = session.lock();
        let state = &mut *guard;
        if !accepts_popups(state, host) || !state.visible_tab(opener) || state.tracks(target_id) {
            return;
        }
        let Some(ownership) = state.tab(opener).map(|tab| tab.record.ownership) else {
            return;
        };
        if !state
            .tab_scope
            .allows(target_id, ownership == TabOwnership::Owned)
        {
            return;
        }
        // A popup the agent would own and that shows nothing is closed.
        if ownership == TabOwnership::Owned && (url.is_empty() || url.starts_with("about:blank")) {
            drop(guard);
            if let Ok(engine) = host.engine() {
                engine.close_tab(target_id);
            }
            return;
        }
        if !policy::allowed_agent_url(url) {
            host.deliver(
                &session.id,
                state,
                popup_warning(tab, &super::events::navigation_refused(url)),
            );
            return;
        }
        // A popup is a `modify` of the page it shows.
        if let Some(evaluator) = &state.evaluator {
            let request = PermissionRequest::Browser {
                action: BrowserAction::Modify,
                url,
            };
            let refused = match evaluator.evaluate(&request) {
                Verdict::Allow => None,
                Verdict::Deny { source } => Some(source),
                Verdict::Ask => {
                    // This thread waits for nothing. The thread of the run
                    // can: it asks the user and takes the tab in. Without a
                    // run there is no tool call to wait in, so the question
                    // is a refusal.
                    let handed_over = state.running
                        && state.run_tx.as_ref().is_some_and(|sender| {
                            sender
                                .send(RunMessage::PopupAsk {
                                    opener: opener.to_owned(),
                                    tab: tab.clone(),
                                })
                                .is_ok()
                        });
                    if handed_over {
                        return;
                    }
                    Some(DenySource::Policy)
                }
            };
            if let Some(source) = refused {
                let reason = denial_message(&request, Path::new(""), source);
                host.deliver(
                    &session.id,
                    state,
                    popup_warning(tab, &format!("{reason}.")),
                );
                return;
            }
        }
        ownership
    };
    attach_popup(host, session, opener, tab, ownership);
}

/// Takes a popup that may join the session into its tab table and tells
/// the prelude.
pub(super) fn attach_popup(
    host: &BrowserHost,
    session: &BrowserSession,
    opener: &str,
    tab: &Value,
    ownership: TabOwnership,
) {
    let Some(target_id) = tab["targetId"].as_str() else {
        return;
    };
    {
        let mut guard = session.lock();
        let state = &mut *guard;
        if !state.visible_tab(opener)
            || state.tracks(target_id)
            || !state
                .tab_scope
                .allows(target_id, ownership == TabOwnership::Owned)
        {
            return;
        }
        let Some(record) = new_record(tab, ownership, TabSource::Popup) else {
            return;
        };
        let entry = TabEntry::new(record);
        let event = json!({"type": "popup", "tab": entry.to_prelude(), "opener": opener});
        state.tabs.push(entry);
        state.dirty = true;
        host.deliver(&session.id, state, event);
    }
    host.refresh_watch(target_id);
    // What the tab reports from now on (navigations, dialogs) is
    // followed; the rest of its preparation waits for its first use.
    if let Ok(engine) = host.engine() {
        host.post(
            engine.as_ref(),
            &Endpoint::Tab(target_id.to_owned()),
            None,
            "Page.enable",
            json!({}),
        );
    }
}

fn accepts_popups(state: &SessionState, host: &BrowserHost) -> bool {
    state.running
        || state
            .last_run_end
            .is_some_and(|ended| ended.elapsed() <= host.options().popup_grace)
}
