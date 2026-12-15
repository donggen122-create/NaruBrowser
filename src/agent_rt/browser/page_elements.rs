//! Live elements of the current document and explicitly opened page popups.
use super::*;

impl Run<'_> {
    pub(super) fn request_notifications(&self, a: &Value) -> Handled {
        let target = self.target(a)?;
        if !self
            .session
            .lock()
            .tab(target)
            .is_some_and(|tab| tab.record.ownership == TabOwnership::Owned)
        {
            return Err(bad(
                "Request notifications from a tab opened by this session.",
            ));
        }
        self.tab_ready(target)?;
        let doc = self.top_document(target)?;
        Self::workable(target, &doc.2)?;
        self.permit(OpClass::Modify, &doc.2)?;
        if self.top_document(target)? != doc {
            return Err(bad("The page navigated."));
        }
        let world = self.world(target, "")?;
        // Chromium owns the site prompt. A refusal or dismissal never changes the setting here.
        let answer = self.call_in_world(target, &world,
            "async function(href){if(location.href!==href||!isSecureContext||typeof Notification==='undefined')return 'denied';if(Notification.permission!=='default')return Notification.permission;return await Notification.requestPermission()}",
            json!([{"value":doc.2}]), true)?;
        if self.top_document(target)? != doc {
            return Err(bad("The page navigated."));
        }
        let permission = answer
            .pointer("/result/value")
            .and_then(Value::as_str)
            .unwrap_or("denied");
        value(json!(permission))
    }

    pub(super) fn open_popup(&self, a: &Value) -> Handled {
        let target = self.target(a)?;
        let url = text(a, "url")?;
        Self::guard(url)?;
        if !self
            .session
            .lock()
            .tab(target)
            .is_some_and(|tab| tab.record.ownership == TabOwnership::Owned)
        {
            return Err(bad("Open popups from a tab owned by this session."));
        }
        self.tab_ready(target)?;
        let document = self.top_document(target)?;
        Self::workable(target, &document.2)?;
        self.permit(OpClass::Modify, &document.2)?;
        if url != document.2 {
            self.permit(OpClass::Modify, url)?;
        }
        if self.top_document(target)? != document {
            return Err(bad("The opener navigated."));
        }
        let world = self.world(target, "")?;
        let answer = self.call_in_world(target, &world,
            "function(href,url){if(location.href!==href)return false;return !!window.open(url,'_blank')}",
            json!([{"value":document.2},{"value":url}]), true)?;
        if answer.pointer("/result/value") != Some(&Value::Bool(true)) {
            return Err(bad("The browser did not open the popup."));
        }
        value(Value::Null)
    }

    pub(super) fn chooser_element(&self, a: &Value) -> Handled {
        let target = self.target(a)?;
        let id = a["id"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .ok_or_else(|| bad(CHOOSER_GONE))?;
        let chooser = {
            let state = self.session.lock();
            let tab = state
                .tab(target)
                .ok_or_else(|| OpError::not_tracked(target))?;
            if tab.record.ownership != TabOwnership::Owned {
                return Err(bad(CHOOSER_OWNED));
            }
            tab.choosers
                .get(&id)
                .filter(|c| state.running && c.run == state.runs)
                .cloned()
                .ok_or_else(|| bad(CHOOSER_GONE))?
        };
        let backend = chooser.backend_node_id.ok_or_else(|| bad(CHOOSER_GONE))?;
        let initial = self.top_document(target)?;
        if chooser.loader_id != initial.1 {
            return Err(bad(PAGE_CHANGED));
        }
        Self::workable(target, &initial.2)?;
        self.permit(OpClass::Read, &initial.2)?;
        let key = if chooser.frame_id == initial.0 {
            String::new()
        } else {
            let state = self.session.lock();
            let Some(key) = state
                .tab(target)
                .and_then(|tab| tab.keys.get(&chooser.frame_id))
            else {
                return value(json!({"needsFrame":true}));
            };
            key.clone()
        };
        let world = self.world(target, &key)?;
        let session = world.cdp_session.as_deref();
        if session != chooser.cdp_session.as_deref() {
            return Err(bad(PAGE_CHANGED));
        }
        let resolved = self.cdp(
            target,
            session,
            "DOM.resolveNode",
            json!({"backendNodeId":backend, "executionContextId":world.context}),
        )?;
        let object = resolved
            .pointer("/object/objectId")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(PAGE_CHANGED))?;
        let result = (|| {
            let location = self.cdp(target, session, "Runtime.callFunctionOn", json!({
                "objectId":object, "functionDeclaration":"function(){return [location.href,globalThis.origin]}", "returnByValue":true
            }))?;
            let href = location
                .pointer("/result/value/0")
                .and_then(Value::as_str)
                .ok_or_else(|| bad(PAGE_CHANGED))?;
            let origin = location
                .pointer("/result/value/1")
                .and_then(Value::as_str)
                .ok_or_else(|| bad(PAGE_CHANGED))?;
            let dest = upload_destination(href, origin, &initial.2)?;
            if dest != initial.2 {
                self.permit(OpClass::Read, &dest)?;
            }
            if self.top_document(target)? != initial {
                return Err(bad(PAGE_CHANGED));
            }
            let answer = self.cdp(target, session, "Runtime.callFunctionOn", json!({
                "objectId":object, "functionDeclaration":"function(href){if(location.href!==href || !(this instanceof HTMLInputElement) || this.type!=='file') return null;return globalThis.__naruHelper.holdElement(this)}",
                "arguments":[{"value":href}],"returnByValue":true
            }))?;
            let token = answer
                .pointer("/result/value")
                .and_then(Value::as_str)
                .ok_or_else(|| bad(PAGE_CHANGED))?;
            value(json!({"f":key,"id":token}))
        })();
        self.release(target, session, object);
        result
    }
}
