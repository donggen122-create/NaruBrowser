//! A document may veto discard with one bit. No field names, values, selectors or
//! keystrokes leave the page. Never expose a callable binding on window.
use cef::*;
use std::{cell::Cell, cell::RefCell, collections::HashSet, rc::Rc as LocalRc};

const EDITED: &str = "naru:edited-document";

// CEF dispatches client messages, commits, close and the discard sweep on the UI thread.
thread_local! {
    static EDITED_TABS: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
}

pub(crate) fn has_edits(id: i32) -> bool {
    EDITED_TABS.with(|set| set.borrow().contains(&id))
}

pub(crate) fn clear(id: i32) {
    EDITED_TABS.with(|set| set.borrow_mut().remove(&id));
}

fn remember(id: i32) {
    EDITED_TABS.with(|set| set.borrow_mut().insert(id));
}

pub(crate) fn receive(
    browser: Option<&mut Browser>,
    frame: Option<&mut Frame>,
    source: ProcessId,
    message: Option<&mut ProcessMessage>,
) -> i32 {
    let (Some(browser), Some(frame), Some(message)) = (browser, frame, message) else {
        return 0;
    };
    if source != ProcessId::RENDERER
        || CefString::from(&message.name()).to_string() != EDITED
        || frame.is_valid() == 0
        || frame.browser().map(|b| b.identifier()) != Some(browser.identifier())
    {
        return 0;
    }
    // Identity is provided by CEF. A frame can only protect its own tab, never
    // clear a veto or request a privileged action.
    remember(browser.identifier());
    1
}

fn observes(url: &str, child: bool) -> bool {
    url.starts_with("https://")
        || url.starts_with("http://")
        || (child && matches!(url, "about:blank" | "about:srcdoc" | ""))
        || (child && (url.starts_with("blob:") || url.starts_with("data:")))
}

wrap_render_process_handler! {
    pub struct EditObserver;

    impl RenderProcessHandler {
        fn on_context_created(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let (Some(frame), Some(context)) = (frame, context) else { return };
            if !observes(&CefString::from(&frame.url()).to_string(), frame.is_main() == 0) {
                return;
            }
            let Some(window) = context.global() else { return };
            let Some(listen) = window.value_bykey(Some(&CefString::from("addEventListener"))) else { return };
            let mut handler = EditListener::new(LocalRc::new(Cell::new(false)));
            let Some(callback) = v8_value_create_function(
                Some(&CefString::from("onDocumentEdit")), Some(&mut handler)
            ) else { return };
            // Capture before site code. Native DOM registration works under strict CSP,
            // with no eval, page-visible property or background polling.
            for event in ["input", "change", "pageshow"] {
                let args = [
                    v8_value_create_string(Some(&CefString::from(event))),
                    Some(callback.clone()),
                    v8_value_create_bool(1),
                ];
                let _ = listen.execute_function(Some(&mut window.clone()), Some(&args));
            }
        }
    }
}

wrap_v8_handler! {
    struct EditListener {
        edited: LocalRc<Cell<bool>>,
    }

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> i32 {
            let Some([Some(event)]) = arguments else { return 1 };
            let prop = |key: &str| event.value_bykey(Some(&CefString::from(key)));
            let flag = |key| prop(key).is_some_and(|v| v.is_bool() != 0 && v.bool_value() != 0);
            if !flag("isTrusted") { return 1; }
            // A restored document can revive unsent data without another input event.
            if self.edited.get() {
                if !flag("persisted") { return 1; }
            } else if prop("type").is_none_or(|v| {
                !matches!(CefString::from(&v.string_value()).to_string().as_str(), "input" | "change")
            }) {
                return 1;
            }
            if let (Some(frame), Some(mut message)) = (
                v8_context_get_current_context().and_then(|ctx| ctx.frame()),
                process_message_create(Some(&CefString::from(EDITED))),
            ) {
                frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
                self.edited.set(true);
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_guard_is_per_tab_idempotent_and_clears_on_document_replacement() {
        remember(41);
        remember(41);
        assert!(has_edits(41));
        assert!(!has_edits(42));
        clear(42);
        assert!(has_edits(41));
        clear(41);
        assert!(!has_edits(41));
    }

    #[test]
    fn edit_guard_avoids_internal_pages_and_includes_embedded_editors() {
        assert!(observes("https://example.test/", false));
        assert!(observes("about:srcdoc", true));
        assert!(!observes("about:blank", false));
        assert!(!observes("chrome-extension://naru/newtab.html", false));
        assert!(!observes("devtools://devtools/", false));
    }
}
