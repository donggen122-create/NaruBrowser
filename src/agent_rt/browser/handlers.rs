//! The host operations of the REPL prelude (cef-host/repl/OPS.md, 3 and 6).
//!
//! Every operation is judged before it runs: its class comes from the table
//! of `ops.json`, the address is the one the tab shows at that moment, and
//! the answer of the permission evaluator of the session decides. What the
//! message carries is checked for its shape; addresses, coordinates and
//! function sources are the model's own values.

#[path = "skill_scripts.rs"]
mod skill_scripts;
#[path = "page_elements.rs"]
mod page_elements;
#[path = "page_exports.rs"]
mod page_exports;
#[path = "site_fetch.rs"]
mod site_fetch;

use super::events::navigation_refused;
use super::ops::{self, OpClass, PAGE_HELPER_JS};
use super::output::{image_extension, image_format, DISPLAY_INVALID};
use super::run::{exception_text, Reply, Run};
use super::state::{new_record, Frame, TabEntry};
use super::{OpError, PERMISSION_DENIED, TIMEOUT};
use crate::agent_rt::clock::short_id;
use crate::agent_rt::paths;
use crate::agent_rt::permission::{BrowserAction, FileOp, PermissionRequest};
use crate::agent_rt::session::{
    SnapshotRecord, TabOwnership, TabSource, Viewport, MIN_VIEWPORT, TMP_DIR,
};
use crate::agent_rt::tools::{ImageLimits, MAX_SCALED_INPUT_PIXELS};
use crate::agent_url_policy as policy;
use crate::file_attach::image_info;
use base64::Engine as _;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How the page helper is called in the isolated world of a frame.
const HELPER_CALL: &str = "function(n,a){const h=globalThis.__naruHelper;if(!h)return \"__NO_HELPER__\";return h.call(n,a)}";
const NO_HELPER: &str = "__NO_HELPER__";
const WORLD_NAME: &str = "naru-agent";
/// Checks the input of an intercepted file chooser in its own frame and
/// gives back where it is: `[location.href, origin]`.
const CHOOSER_INPUT: &str = "function(n){if(!(this instanceof HTMLInputElement)||this.type!=='file'||!this.isConnected)throw new Error('The file chooser input is no longer an attached file input.');if(this.matches(':disabled'))throw new Error('The file input is disabled.');if(this.webkitdirectory)throw new Error('Directory upload is unavailable.');if(n>1&&!this.multiple)throw new Error('This file chooser accepts only one file.');return [location.href,globalThis.origin]}";
const CHOOSER_OWNED: &str = "File choosers require a tab opened by this session.";
const CHOOSER_GONE: &str =
    "This file chooser is no longer available. Wait for a new filechooser event and use it in the same call.";
const PAGE_CHANGED: &str = "The page changed while choosing files. Select the file input again.";
/// The largest texture a screenshot can be.
const MAX_SCREENSHOT_SIDE: f64 = 16_384.0;
/// The largest image `display` takes.
const MAX_DISPLAY_BYTES: usize = 32 * 1024 * 1024;
/// The largest script or text one operation carries.
const MAX_TEXT_BYTES: usize = 1024 * 1024;
const MAX_KEY_EVENTS: usize = 256;
const DEFAULT_NAVIGATION_MS: u64 = 30_000;
/// How long the answer to a mouse move is waited for: on a tab in the
/// background it can take a second without meaning anything.
const MOUSE_MOVE_WAIT: Duration = Duration::from_secs(1);

// about:blank and srcdoc have no URL of their own. Require a non-opaque
// inherited web origin, and judge it even when it differs from the top page.
fn upload_destination(href: &str, origin: &str, top: &str) -> Result<String, OpError> {
    let refused = || bad("This frame cannot receive a session file.");
    if matches!(href, "about:blank" | "about:srcdoc") {
        let inherited = url::Url::parse(origin).map_err(|_| refused())?;
        let top = url::Url::parse(top).map_err(|_| refused())?;
        if !policy::allowed_agent_url(inherited.as_str()) {
            return Err(refused());
        }
        return Ok(if inherited.origin() == top.origin() {
            top.to_string()
        } else {
            inherited.to_string()
        });
    }
    let mut actual = url::Url::parse(href).map_err(|_| refused())?;
    if origin != actual.origin().ascii_serialization() || !policy::allowed_agent_url(href) {
        return Err(refused());
    }
    actual.set_fragment(None);
    Ok(actual.to_string())
}

type Handled = Result<Reply, OpError>;

fn value(value: Value) -> Handled {
    Ok(Reply::Value(value))
}

fn bad(message: impl Into<String>) -> OpError {
    OpError::named("TypeError", message)
}

fn text<'a>(arguments: &'a Value, name: &str) -> Result<&'a str, OpError> {
    arguments[name]
        .as_str()
        .filter(|text| text.len() <= MAX_TEXT_BYTES)
        .ok_or_else(|| bad(format!("{name} must be a string")))
}

fn optional_text<'a>(arguments: &'a Value, name: &str) -> Result<Option<&'a str>, OpError> {
    match &arguments[name] {
        Value::Null => Ok(None),
        _ => text(arguments, name).map(Some),
    }
}

fn number(arguments: &Value, name: &str, min: f64, max: f64) -> Result<f64, OpError> {
    arguments[name]
        .as_f64()
        .filter(|number| number.is_finite() && (min..=max).contains(number))
        .ok_or_else(|| bad(format!("{name} must be a number from {min} to {max}")))
}

fn optional_number(
    arguments: &Value,
    name: &str,
    min: f64,
    max: f64,
    default: f64,
) -> Result<f64, OpError> {
    match &arguments[name] {
        Value::Null => Ok(default),
        _ => number(arguments, name, min, max),
    }
}

/// A frame key: `""` for the main frame, `f1`, `f2`, ... otherwise.
fn frame_key(arguments: &Value) -> Result<&str, OpError> {
    let key = arguments["f"].as_str().unwrap_or_default();
    let valid = key.is_empty()
        || (key.len() <= 8
            && key.starts_with('f')
            && key[1..].bytes().all(|byte| byte.is_ascii_digit())
            && key.len() > 1);
    if valid {
        Ok(key)
    } else {
        Err(bad("f must be a frame key of a snapshot"))
    }
}

/// An error that goes away when the page helper is put into the frame
/// again: the document of the frame changed under the call.
fn transient(error: &OpError) -> bool {
    [
        "Cannot find context with specified id",
        "Execution context was destroyed",
        "Cannot find context",
        NO_HELPER,
        "Frame with the given id",
        "No frame for given id",
        "No frame with given id",
        "Inspected target navigated or closed",
        "uniqueContextId not found",
    ]
    .iter()
    .any(|known| error.message.contains(known))
}

/// A frame with its isolated world, ready for a call.
struct World {
    cdp_session: Option<String>,
    context: i64,
}

impl Run<'_> {
    /// Carries out one operation of the prelude.
    pub(super) fn handle(&mut self, op: &str, a: &Value) -> Handled {
        match op {
            "out" => self.out(a),
            "tab.activate" => self.tab_activate(a),
            "display" => self.display(a),
            "helper" => self.helper(a),
            "frame.child" => self.frame_child(a),
            "frame.offset" => self.frame_offset(a),
            "snap.swap" => self.snap_swap(a),
            "page.navigate" => self.page_navigate(a),
            "page.history" => self.page_history(a),
            "page.reload" => self.page_reload(a),
            "page.evaluate" => self.page_evaluate(a),
            "skill.installPageScript" => self.skill_page_script(a, true),
            "skill.readPageScript" => self.skill_page_script(a, false),
            "page.requestNotifications" => self.request_notifications(a),
            "page.openPopup" => self.open_popup(a),
            "page.chooserElement" => self.chooser_element(a),
            "page.pdf" => self.page_pdf(a),
            "page.videoFrame" => self.video_frame(a),
            "page.saveVideo" => self.video_save(a),
            "page.fetch" => self.site_fetch(a),
            "page.screenshot" => self.page_screenshot(a),
            "page.setInputFiles" => self.page_set_input_files(a),
            "page.fileChooser" => self.page_file_chooser(a),
            "page.chooserSetFiles" => self.page_chooser_set_files(a),
            "page.console" => self.page_console(a),
            "fs.readdir" => self.fs_readdir(a),
            "fs.readFile" => self.session_file_io(a, FileOp::Read),
            "fs.writeFile" => self.session_file_io(a, FileOp::Write),
            "fs.stat" | "fs.lstat" | "fs.access" | "fs.mkdir" | "fs.copyFile" | "fs.rename"
            | "fs.unlink" | "fs.rm" => self.session_fs(op, a).map(Reply::Value),
            "input.mouse" => self.input_mouse(a),
            "input.keys" => self.input_keys(a),
            "input.text" => self.input_text(a),
            "input.tap" => self.input_tap(a),
            "tabs.open" => self.tabs_open(a),
            "tabs.close" => self.tabs_close(a),
            "tabs.list" => self.tabs_list(),
            "tabs.attach" => self.tabs_attach(a),
            "tabs.attachActive" => self.tabs_attach_active(),
            _ => Err(OpError::new(format!("Unknown operation: {op}"))),
        }
    }

    // ------------------------------------------------------------ permission

    /// Asks the permission evaluator of the session. What it asks about
    /// waits for the user (docs/CEF_R4_PERMISSIONS.md, 3), and the clock of
    /// the run stands still for that time.
    pub(super) fn permit(&self, class: OpClass, url: &str) -> Result<(), OpError> {
        let action = match class {
            OpClass::Read => BrowserAction::Read,
            OpClass::Modify => BrowserAction::Modify,
            _ => return Ok(()),
        };
        self.permitted(&PermissionRequest::Browser { action, url }, Path::new(""))
    }

    pub(super) fn download(
        &self,
        target: &str,
        run: u64,
        id: u32,
        original: &str,
        url: &str,
        name: &str,
    ) {
        let result = (|| {
            if !policy::allowed_agent_url(original) || !policy::allowed_agent_url(url) {
                return Err(OpError::new("This download address is not allowed."));
            }
            for address in std::iter::once(original).chain((url != original).then_some(url)) {
                let request = PermissionRequest::Browser {
                    action: BrowserAction::Download,
                    url: address,
                };
                let asks = self.env.gate.evaluator().evaluate(&request)
                    == crate::agent_rt::permission::Verdict::Ask;
                let notify = |waiting| {
                    self.host.deliver(&self.session.id, &mut self.session.lock(), json!({
                    "type":"downloadApproval", "targetId":target, "id":id, "waiting":waiting,
                }))
                };
                if asks {
                    notify(true);
                }
                let decision = self.permitted(&request, Path::new(""));
                if asks {
                    notify(false);
                }
                decision?;
            }
            let state = self.session.lock();
            if self.env.cancel.is_cancelled()
                || !state.running
                || state.download_run != run
                || !state.tab(target).is_some_and(|tab| {
                    tab.record.ownership == crate::agent_rt::session::TabOwnership::Owned
                })
            {
                return Err(OpError::aborted());
            }
            super::download::DownloadFile::prepare(self.env.session_dir, name)
                .map_err(|_| OpError::new("Could not create a private download location."))
        })();
        if let Err(error) = &result {
            let mut state = self.session.lock();
            if state.running && state.download_run == run {
                self.host.deliver(
                    &self.session.id,
                    &mut state,
                    json!({
                        "type":"downloadFailed","targetId":target,"error":error.message
                    }),
                );
            }
        }
        self.engine.decide_download(target, run, id, result.ok());
    }

    pub(super) fn permitted(
        &self,
        request: &PermissionRequest<'_>,
        shown: &Path,
    ) -> Result<(), OpError> {
        let permit = self.env.gate.permit(request, shown);
        self.clock_stood_still(permit.waited);
        match permit.denied {
            Some(message) => Err(OpError::named(PERMISSION_DENIED, message)),
            None => Ok(()),
        }
    }

    /// The target id of the operation, which must be a tab of the session.
    fn target<'a>(&self, a: &'a Value) -> Result<&'a str, OpError> {
        let target_id = a["t"].as_str().unwrap_or_default();
        if target_id.is_empty() || !self.session.lock().visible_tab(target_id) {
            return Err(OpError::not_tracked(target_id));
        }
        Ok(target_id)
    }

    fn current_url(&self, target_id: &str) -> Result<String, OpError> {
        self.session
            .lock()
            .tab(target_id)
            .map(|tab| tab.record.url.clone())
            .ok_or_else(|| OpError::not_tracked(target_id))
    }

    /// A tab that shows a page of Naru or of the browser itself is not
    /// worked on, however it got there: the user may take a borrowed tab to
    /// the settings while the agent is idle, and the guard of the engine
    /// watches such a tab only during a run. The blank document, the page
    /// of a failed load and documents a page made itself are left alone.
    fn workable(target_id: &str, url: &str) -> Result<(), OpError> {
        let scheme = url
            .split_once(':')
            .map(|(scheme, _)| scheme.to_ascii_lowercase())
            .unwrap_or_default();
        let refused = match scheme.as_str() {
            "http" | "https" => !policy::allowed_agent_url(url),
            "chrome" | "chrome-extension" | "chrome-untrusted" | "devtools" | "file"
            | "view-source" => true,
            _ => false,
        };
        if refused {
            Err(OpError::new(format!(
                "Tab {target_id} shows a page of the browser itself. The agent does not work on \
                 such a page."
            )))
        } else {
            Ok(())
        }
    }

    /// The tab of an operation of this class: tracked, not at a page of the
    /// browser itself, allowed for the address it shows now, and prepared.
    fn tab_for<'a>(&self, a: &'a Value, class: OpClass) -> Result<&'a str, OpError> {
        let target_id = self.target(a)?;
        let url = self.current_url(target_id)?;
        Self::workable(target_id, &url)?;
        self.permit(class, &url)?;
        self.tab_ready(target_id)?;
        Ok(target_id)
    }

    // ------------------------------------------------------------ tabs

    /// Enables what the host needs on a tab, once, and switches focus
    /// emulation on for the run: with it a tab in the background takes
    /// trusted input, and the tab and the focus the user has stay as they
    /// are (docs/CEF_R3_SPIKE.md, 10.3).
    fn tab_ready(&self, target_id: &str) -> Result<(), OpError> {
        let (prepared, focus_on) = {
            let state = self.session.lock();
            let tab = state
                .tab(target_id)
                .ok_or_else(|| OpError::not_tracked(target_id))?;
            (tab.prepared, tab.focus_on)
        };
        if !prepared {
            self.prepare_tab(target_id)?;
        }
        if !focus_on {
            self.cdp(
                target_id,
                None,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            )?;
            if let Some(tab) = self.session.lock().tab_mut(target_id) {
                tab.focus_on = true;
                tab.focus_stale = false;
            }
        }
        Ok(())
    }

    fn prepare_tab(&self, target_id: &str) -> Result<(), OpError> {
        self.cdp(target_id, None, "Page.enable", json!({}))?;
        self.cdp(target_id, None, "Runtime.enable", json!({}))?;
        // Console messages of the page and cross-site frames: the tab works
        // without them.
        let _ = self.cdp(target_id, None, "DOM.enable", json!({}));
        let _ = self.cdp(target_id, None, "Log.enable", json!({}));
        let _ = self.cdp(
            target_id,
            None,
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
        );
        let (frame, _) = self.main_frame(target_id)?;
        let viewport = self
            .cdp(
                target_id,
                None,
                "Runtime.evaluate",
                json!({"expression": "[window.innerWidth, window.innerHeight]", "returnByValue": true}),
            )
            .ok()
            .and_then(|answer| {
                let size = answer.pointer("/result/value")?.as_array()?.clone();
                Some((size.first()?.as_u64()?, size.get(1)?.as_u64()?))
            });
        let mut state = self.session.lock();
        let tab = state
            .tab_mut(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?;
        tab.prepared = true;
        tab.frames.entry(String::new()).or_insert(frame);
        // A measured size below the smallest real one is not believed: the
        // stored size, or the default, stands.
        if let Some((width, height)) = viewport {
            if width >= u64::from(MIN_VIEWPORT.width) && height >= u64::from(MIN_VIEWPORT.height) {
                tab.record.viewport = Viewport {
                    width: width.min(100_000) as u32,
                    height: height.min(100_000) as u32,
                };
            }
        }
        state.dirty = true;
        Ok(())
    }

    /// Asks the tab for its main frame and notes its document.
    fn main_frame(&self, target_id: &str) -> Result<(Frame, String), OpError> {
        let tree = self.cdp(target_id, None, "Page.getFrameTree", json!({}))?;
        let main = &tree["frameTree"]["frame"];
        let frame_id = main["id"]
            .as_str()
            .ok_or_else(|| OpError::new("The tab did not report its main frame."))?
            .to_owned();
        let url = main["url"].as_str().unwrap_or_default().to_owned();
        let mut state = self.session.lock();
        if let Some(tab) = state.tab_mut(target_id) {
            let loader = main["loaderId"].as_str().map(str::to_owned);
            if tab.loader_id.is_some() && tab.loader_id != loader {
                tab.document_changed();
            }
            tab.loader_id = loader;
            if !url.is_empty() && tab.record.url != url {
                tab.record.url = url.clone();
                tab.record.last_snapshot = None;
            }
        }
        Ok((
            Frame {
                frame_id,
                cdp_session: None,
                context: None,
                parent: String::new(),
            },
            url,
        ))
    }

    /// Input reaches a tab in the background only with focus emulation
    /// switched on after its document was made; after a change of the
    /// document it is switched off and on again.
    fn refresh_focus(&self, target_id: &str) -> Result<(), OpError> {
        let stale = self
            .session
            .lock()
            .tab(target_id)
            .is_some_and(|tab| tab.focus_stale);
        if stale {
            for enabled in [false, true] {
                self.cdp(
                    target_id,
                    None,
                    "Emulation.setFocusEmulationEnabled",
                    json!({"enabled": enabled}),
                )?;
            }
            if let Some(tab) = self.session.lock().tab_mut(target_id) {
                tab.focus_stale = false;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ frames

    /// The isolated world of a frame with the page helper in it, made when
    /// it is missing (cef-host/repl/OPS.md, 6.1).
    fn world(&self, target_id: &str, key: &str) -> Result<World, OpError> {
        let known = self
            .session
            .lock()
            .tab(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?
            .frames
            .get(key)
            .cloned();
        let frame = match known {
            Some(frame) => frame,
            None if key.is_empty() => {
                let (frame, _) = self.main_frame(target_id)?;
                if let Some(tab) = self.session.lock().tab_mut(target_id) {
                    tab.frames.insert(String::new(), frame.clone());
                }
                frame
            }
            None => {
                return Err(OpError::new(format!(
                    "Frame {key} is not known. Take a new snapshot."
                )))
            }
        };
        if let Some(context) = frame.context {
            return Ok(World {
                cdp_session: frame.cdp_session,
                context,
            });
        }
        let cdp_session = frame.cdp_session.as_deref();
        let made = self.cdp(
            target_id,
            cdp_session,
            "Page.createIsolatedWorld",
            json!({"frameId": frame.frame_id, "worldName": WORLD_NAME}),
        )?;
        let context = made["executionContextId"]
            .as_i64()
            .ok_or_else(|| OpError::new("Execution context was destroyed (no isolated world)"))?;
        let installed = self.cdp(
            target_id,
            cdp_session,
            "Runtime.evaluate",
            json!({"expression": PAGE_HELPER_JS, "contextId": context, "returnByValue": true}),
        )?;
        if !installed["exceptionDetails"].is_null() {
            return Err(OpError::new(format!(
                "Execution context was destroyed (page helper: {})",
                exception_text(&installed["exceptionDetails"])
            )));
        }
        if let Some(tab) = self.session.lock().tab_mut(target_id) {
            if let Some(known) = tab.frames.get_mut(key) {
                if known.frame_id == frame.frame_id {
                    known.context = Some(context);
                }
            }
        }
        Ok(World {
            cdp_session: frame.cdp_session,
            context,
        })
    }

    /// Runs `work` in a frame. When the document of the frame changed in
    /// between, the page helper is put in again and the work is repeated:
    /// ten times, 200 ms apart (Naru runtime specification, 3.8).
    fn in_frame<T>(
        &self,
        target_id: &str,
        key: &str,
        work: impl Fn(&World) -> Result<T, OpError>,
    ) -> Result<T, OpError> {
        let options = *self.host.options();
        let mut last = None;
        for attempt in 0..options.inject_retries.max(1) {
            if attempt > 0 && !self.pause(options.inject_retry_delay.as_millis() as u64) {
                break;
            }
            match self.world(target_id, key).and_then(|world| work(&world)) {
                Ok(done) => return Ok(done),
                Err(error) if transient(&error) => {
                    if let Some(tab) = self.session.lock().tab_mut(target_id) {
                        if key.is_empty() {
                            // The main document changed: every frame key
                            // of the tab is gone with it.
                            tab.frames.clear();
                            tab.keys.clear();
                        } else if let Some(frame) = tab.frames.get_mut(key) {
                            frame.context = None;
                        }
                    }
                    last = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(OpError::aborted))
    }

    /// Calls a function in a world and returns the string it gives back.
    fn call_in_world(
        &self,
        target_id: &str,
        world: &World,
        declaration: &str,
        arguments: Value,
        user_gesture: bool,
    ) -> Result<Value, OpError> {
        let answer = self.cdp(
            target_id,
            world.cdp_session.as_deref(),
            "Runtime.callFunctionOn",
            json!({
                "executionContextId": world.context,
                "functionDeclaration": declaration,
                "arguments": arguments,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": user_gesture,
            }),
        )?;
        Ok(answer)
    }

    fn helper(&mut self, a: &Value) -> Handled {
        let name = a["fn"].as_str().unwrap_or_default();
        // The class of the table decides, not the message.
        let Some(class) = ops::table().helper(name) else {
            return Err(OpError::new(format!(
                "Unknown page helper function: {name}"
            )));
        };
        let key = frame_key(a)?;
        let arguments = match &a["args"] {
            Value::Null => json!([]),
            arguments @ Value::Array(_) => arguments.clone(),
            _ => return Err(bad("args must be an array")),
        };
        let target_id = self.tab_for(a, class)?;
        let raw = self.in_frame(target_id, key, |world| {
            let answer = self.call_in_world(
                target_id,
                world,
                HELPER_CALL,
                json!([{"value": name}, {"value": arguments}]),
                false,
            )?;
            if !answer["exceptionDetails"].is_null() {
                return Err(OpError::new(exception_text(&answer["exceptionDetails"])));
            }
            match answer.pointer("/result/value").and_then(Value::as_str) {
                Some(NO_HELPER) | None => Err(OpError::new(NO_HELPER)),
                Some(json) => Ok(json.to_owned()),
            }
        })?;
        Ok(Reply::Raw(raw))
    }

    /// The key of a child frame selected by a locator chain or snapshot ref
    /// (cef-host/repl/OPS.md, 6.2).
    fn frame_child(&mut self, a: &Value) -> Handled {
        let key = frame_key(a)?.to_owned();
        let chain = match a.get("chain") {
            Some(chain) if chain.is_array() => chain.clone(),
            Some(_) => return Err(bad("chain must be an array")),
            None => json!([{"k": "ref", "ref": text(a, "ref")?}]),
        };
        let target_id = self.tab_for(a, OpClass::None)?;
        let found = self.in_frame(target_id, &key, |world| {
            let cdp_session = world.cdp_session.as_deref();
            let handle = self.cdp(
                target_id,
                cdp_session,
                "Runtime.callFunctionOn",
                json!({
                    "executionContextId": world.context,
                    "functionDeclaration":
                        "function(chain){return globalThis.__naruHelper.elementFor(chain, true)}",
                    "arguments": [{"value": chain}],
                    "returnByValue": false,
                }),
            )?;
            if !handle["exceptionDetails"].is_null() {
                return Err(OpError::new(exception_text(&handle["exceptionDetails"])));
            }
            let Some(object_id) = handle.pointer("/result/objectId").and_then(Value::as_str) else {
                return Ok(None);
            };
            let described = self.cdp(
                target_id,
                cdp_session,
                "DOM.describeNode",
                json!({"objectId": object_id}),
            );
            let _ = self.cdp(
                target_id,
                cdp_session,
                "Runtime.releaseObject",
                json!({"objectId": object_id}),
            );
            let frame_id = described?
                .pointer("/node/frameId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(frame_id.map(|frame_id| (frame_id, world.cdp_session.clone())))
        })?;
        let Some((frame_id, parent_session)) = found else {
            return value(Value::Null);
        };
        let mut state = self.session.lock();
        let tab = state
            .tab_mut(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?;
        if let Some(known) = tab.keys.get(&frame_id) {
            return value(json!({"f": known}));
        }
        // A frame of another site runs in a process of its own and is
        // reached through its own CDP session; any other frame through the
        // session of the frame around it.
        let cdp_session = tab.children.get(&frame_id).cloned().or(parent_session);
        let new_key = format!("f{}", tab.next_frame);
        tab.next_frame += 1;
        tab.keys.insert(frame_id.clone(), new_key.clone());
        tab.frames.insert(
            new_key.clone(),
            Frame {
                frame_id,
                cdp_session,
                context: None,
                parent: key,
            },
        );
        value(json!({"f": new_key}))
    }

    /// Where the origin of a frame is in the viewport of the page
    /// (cef-host/repl/OPS.md, 6.3).
    fn origin(&self, target_id: &str, key: &str, depth: u32) -> Result<(f64, f64), OpError> {
        if key.is_empty() {
            return Ok((0.0, 0.0));
        }
        if depth > 16 {
            return Err(OpError::new(
                "The frames of the page are nested too deeply.",
            ));
        }
        let unknown = || OpError::new(format!("Frame {key} is not known. Take a new snapshot."));
        let (frame, parent, base) = {
            let state = self.session.lock();
            let tab = state
                .tab(target_id)
                .ok_or_else(|| OpError::not_tracked(target_id))?;
            let frame = tab.frames.get(key).cloned().ok_or_else(unknown)?;
            let parent = tab.frames.get(&frame.parent).cloned().ok_or_else(unknown)?;
            // The numbers of the owner element are those of the process the
            // parent frame lives in: the page itself, or a cross-site frame
            // whose own origin is added.
            let base = parent.cdp_session.as_ref().and_then(|session| {
                tab.frames
                    .iter()
                    .find(|(_, other)| {
                        other.cdp_session.as_ref() == Some(session)
                            && tab
                                .frames
                                .get(&other.parent)
                                .is_none_or(|above| above.cdp_session.as_ref() != Some(session))
                    })
                    .map(|(base, _)| base.clone())
            });
            (frame, parent, base)
        };
        let owner = self.cdp(
            target_id,
            parent.cdp_session.as_deref(),
            "DOM.getFrameOwner",
            json!({"frameId": frame.frame_id}),
        )?;
        let quads = self.cdp(
            target_id,
            parent.cdp_session.as_deref(),
            "DOM.getContentQuads",
            json!({"backendNodeId": owner["backendNodeId"]}),
        )?;
        let corner = quads
            .pointer("/quads/0")
            .and_then(Value::as_array)
            .and_then(|quad| Some((quad.first()?.as_f64()?, quad.get(1)?.as_f64()?)))
            .ok_or_else(|| OpError::new(format!("Frame {key} is not visible.")))?;
        let (base_x, base_y) = match base {
            Some(base) if base != key => self.origin(target_id, &base, depth + 1)?,
            _ => (0.0, 0.0),
        };
        Ok((corner.0 + base_x, corner.1 + base_y))
    }

    fn frame_offset(&mut self, a: &Value) -> Handled {
        let key = frame_key(a)?;
        let target_id = self.tab_for(a, OpClass::None)?;
        let (x, y) = self.origin(target_id, key, 0)?;
        value(json!({"x": x, "y": y}))
    }

    fn session_file_io(&mut self, a: &Value, op: FileOp) -> Handled {
        use super::session_files;
        let raw = text(a, "path")?;
        let session = self.env.session_dir;
        let path = session_files::resolve(session, raw, op == FileOp::Write).map_err(bad)?;
        if self.env.gate.evaluator().is_state_file(&path) {
            return Err(bad("This path is reserved for session state."));
        }
        let bytes = if op == FileOp::Write {
            let data = a
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("Missing file data."))?;
            if data.len() > 4 * session_files::MAX_BYTES.div_ceil(3) {
                return Err(bad("File exceeds 1 MiB."));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| bad("Invalid base64 file data."))?;
            if bytes.len() > session_files::MAX_BYTES {
                return Err(bad("File exceeds 1 MiB."));
            }
            Some(bytes)
        } else {
            None
        };
        self.permitted(&PermissionRequest::File { op, path: &path }, Path::new(raw))?;
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        if let Some(bytes) = bytes {
            session_files::write(session, raw, &path, &bytes).map_err(bad)?;
            if let Some(relative) = paths::session_relative(&path, session) {
                if relative
                    .split_once('/')
                    .is_some_and(|(dir, _)| dir.eq_ignore_ascii_case("artifacts"))
                    && !self.artifacts.contains(&relative)
                {
                    self.artifacts.push(relative);
                }
            }
            value(Value::Null)
        } else {
            let bytes = session_files::read(session, raw, &path).map_err(bad)?;
            value(json!(
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ))
        }
    }

    /// Sorted entry names of a session folder, judged as a file read. The
    /// answer holds names only, never a path.
    fn fs_readdir(&self, a: &Value) -> Handled {
        let raw = a
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(super::upload::INVALID))?;
        let dir = super::upload::folder(self.env.session_dir, raw).map_err(bad)?;
        let evaluator = self.env.gate.evaluator();
        if evaluator.is_state_file(&dir) {
            return Err(bad(super::upload::INVALID));
        }
        self.permitted(
            &PermissionRequest::File {
                op: FileOp::Read,
                path: &dir,
            },
            Path::new(raw),
        )?;
        // The folder may have been swapped while the user was asked.
        if super::upload::folder(self.env.session_dir, raw).map_err(bad)? != dir {
            return Err(bad(super::upload::INVALID));
        }
        let names = super::upload::names(&dir, raw.eq_ignore_ascii_case("tmp"), |path| {
            evaluator.is_state_file(path)
        })
        .map_err(bad)?;
        value(json!(names))
    }

    /// The session files of `a.paths`, each with the path the model gave.
    /// No permission is asked here.
    fn session_files<'a>(&self, a: &'a Value) -> Result<Vec<(&'a str, PathBuf)>, OpError> {
        let names = a
            .get("paths")
            .and_then(Value::as_array)
            .filter(|names| names.len() <= super::upload::MAX_FILES)
            .ok_or_else(|| bad("paths must be an array of at most 32 session file paths"))?;
        names
            .iter()
            .map(|name| {
                let raw = name.as_str().ok_or_else(|| bad(super::upload::INVALID))?;
                let path = super::upload::path(self.env.session_dir, raw).map_err(bad)?;
                if self.env.gate.evaluator().is_state_file(&path) {
                    return Err(bad(super::upload::INVALID));
                }
                Ok((raw, path))
            })
            .collect()
    }

    /// The main document of a tab: frame id, loader id and address.
    fn top_document(&self, target: &str) -> Result<(String, Option<String>, String), OpError> {
        let (frame, url) = self.main_frame(target)?;
        let loader = self
            .session
            .lock()
            .tab(target)
            .and_then(|tab| tab.loader_id.clone());
        Ok((frame.frame_id, loader, url))
    }

    /// `modify` on the page and a file read of every selected file.
    fn permit_files(&self, url: &str, checked: &[(&str, PathBuf)]) -> Result<(), OpError> {
        if !policy::allowed_agent_url(url) {
            return Err(bad("This page cannot receive a session file."));
        }
        self.permit(OpClass::Modify, url)?;
        for (raw, path) in checked {
            self.permitted(
                &PermissionRequest::File {
                    op: FileOp::Read,
                    path,
                },
                Path::new(raw),
            )?;
        }
        Ok(())
    }

    /// Resolve both permission checks before handing paths to CDP.
    fn page_set_input_files(&self, a: &Value) -> Handled {
        let chain = a
            .get("chain")
            .filter(|chain| chain.is_array())
            .ok_or_else(|| bad("chain must be an array"))?;
        let checked = self.session_files(a)?;
        let target = self.target(a)?;
        let key = frame_key(a)?;
        let document = || self.top_document(target);
        let initial = document()?;
        self.permit_files(&initial.2, &checked)?;
        self.tab_ready(target)?;
        if document()? != initial {
            return Err(bad(PAGE_CHANGED));
        }
        let world = self.in_frame(target, key, |world| {
            Ok(World {
                cdp_session: world.cdp_session.clone(),
                context: world.context,
            })
        })?;
        let location = self.call_in_world(
            target,
            &world,
            "function(){return [location.href,globalThis.origin]}",
            json!([]),
            false,
        )?;
        let href = location
            .pointer("/result/value/0")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("The file input's page is unavailable."))?;
        let origin = location
            .pointer("/result/value/1")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let destination = upload_destination(href, origin, &initial.2)?;
        if destination != initial.2 {
            self.permit(OpClass::Modify, &destination)?;
        }
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        if document()? != initial {
            return Err(bad(PAGE_CHANGED));
        }

        let handles = self.open_files(&checked)?;
        let cdp_session = world.cdp_session.as_deref();
        let handle = self.cdp(
            target, cdp_session, "Runtime.callFunctionOn",
            json!({
                "executionContextId": world.context, "returnByValue": false,
                "functionDeclaration": "function(chain,n,url,origin){return globalThis.__naruHelper.fileInputFor(chain,n,url,origin)}",
                "arguments": [{"value": chain}, {"value": handles.len()}, {"value": href}, {"value": origin}],
            }),
        )?;
        if !handle["exceptionDetails"].is_null() {
            return Err(bad(exception_text(&handle["exceptionDetails"])));
        }
        let object_id = handle
            .pointer("/result/objectId")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("The file input is no longer attached."))?;
        let applied = self.assign_files(target, cdp_session, object_id, href, origin, &checked);
        self.release(target, cdp_session, object_id);
        drop(handles);
        applied?;
        value(Value::Null)
    }

    /// Opens the selected files again, as they are now: a path that leads
    /// elsewhere than when it was judged is refused. The handles are held
    /// through the CDP command.
    fn open_files(&self, checked: &[(&str, PathBuf)]) -> Result<Vec<fs::File>, OpError> {
        checked
            .iter()
            .map(|(raw, expected)| {
                let current = super::upload::path(self.env.session_dir, raw).map_err(bad)?;
                if &current != expected {
                    return Err(bad(super::upload::INVALID));
                }
                super::upload::open(&current).map_err(bad)
            })
            .collect()
    }

    fn release(&self, target: &str, cdp_session: Option<&str>, object_id: &str) {
        let _ = self.cdp(
            target,
            cdp_session,
            "Runtime.releaseObject",
            json!({"objectId": object_id}),
        );
    }

    /// Puts the selected files into a checked file input, or clears it.
    /// Nothing is submitted or clicked.
    fn assign_files(
        &self,
        target: &str,
        cdp_session: Option<&str>,
        object_id: &str,
        href: &str,
        origin: &str,
        checked: &[(&str, PathBuf)],
    ) -> Result<(), OpError> {
        let files: Vec<_> = checked
            .iter()
            .map(|(_, path)| paths::without_verbatim(path))
            .collect();
        if self.env.cancel.is_cancelled() {
            Err(OpError::aborted())
        } else if files.is_empty() {
            // Chromium's native setter leaves the selection unchanged for an empty path list.
            // HTML permits assigning an empty value to a verified file input.
            self.cdp(
                target,
                cdp_session,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": "function(url,origin){if(location.href!==url||globalThis.origin!==origin||!(this instanceof HTMLInputElement)||this.type!=='file'||!this.isConnected||this.matches(':disabled')||this.webkitdirectory)throw new Error('The file input changed.');if(this.files.length){this.value='';this.dispatchEvent(new Event('input',{bubbles:true,composed:true}));this.dispatchEvent(new Event('change',{bubbles:true}));}return this.files.length;}",
                    "arguments": [{"value": href}, {"value": origin}],
                    "returnByValue": true,
                }),
            ).and_then(|answer| {
                if answer.pointer("/result/value").and_then(Value::as_u64) == Some(0) {
                    Ok(())
                } else {
                    Err(bad("The file input could not be cleared."))
                }
            })
        } else {
            // Select files in the input without issuing a submit/click command.
            self.cdp(
                target,
                cdp_session,
                "DOM.setFileInputFiles",
                json!({"objectId": object_id, "files": files}),
            )
            .map(|_| ())
        }
    }

    // ------------------------------------------------------------ file chooser

    /// Switches the interception of the native file chooser of a tab on or
    /// off for the `filechooser` listeners of the running call
    /// (`Page.setInterceptFileChooserDialog`). Only a tab this session
    /// opened; the run switches it off when it ends (`close_run`).
    fn page_file_chooser(&self, a: &Value) -> Handled {
        let on = a["on"]
            .as_bool()
            .ok_or_else(|| bad("on must be a boolean"))?;
        let target = self.target(a)?;
        if on {
            let owned = self
                .session
                .lock()
                .tab(target)
                .is_some_and(|tab| tab.record.ownership == TabOwnership::Owned);
            if !owned {
                return Err(bad(CHOOSER_OWNED));
            }
            self.tab_for(a, OpClass::None)?;
            // The document of the tab now: a chooser belongs to the one it
            // opened in (`Chooser::loader_id`).
            self.top_document(target)?;
        }
        // Marked first: a cross-site frame that attaches from now on is
        // switched by the engine thread (events.rs).
        let children: Vec<String> = {
            let mut state = self.session.lock();
            let tab = state
                .tab_mut(target)
                .ok_or_else(|| OpError::not_tracked(target))?;
            tab.chooser = on;
            tab.children.values().cloned().collect()
        };
        let params = json!({"enabled": on});
        let main = self.cdp(
            target,
            None,
            "Page.setInterceptFileChooserDialog",
            params.clone(),
        );
        for child in &children {
            let _ = self.cdp(
                target,
                Some(child.as_str()),
                "Page.setInterceptFileChooserDialog",
                params.clone(),
            );
        }
        if let Err(error) = main {
            if on {
                // Not intercepted: the listener is refused, and nothing is
                // left switched on.
                if let Some(tab) = self.session.lock().tab_mut(target) {
                    tab.chooser = false;
                }
                for child in &children {
                    let _ = self.cdp(
                        target,
                        Some(child.as_str()),
                        "Page.setInterceptFileChooserDialog",
                        json!({"enabled": false}),
                    );
                }
            }
            return Err(error);
        }
        value(Value::Null)
    }

    /// `chooser.setFiles(paths)`: the session files go into the input of a
    /// file chooser the page opened in this run, under the same checks as
    /// `page.setInputFiles`. A chooser is used once.
    fn page_chooser_set_files(&self, a: &Value) -> Handled {
        let id = a["id"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .ok_or_else(|| bad("id must be the id of a file chooser"))?;
        let checked = self.session_files(a)?;
        let target = self.target(a)?;
        let chooser = {
            let mut state = self.session.lock();
            let run = state.runs;
            let running = state.running;
            let tab = state
                .tab_mut(target)
                .ok_or_else(|| OpError::not_tracked(target))?;
            if tab.record.ownership != TabOwnership::Owned {
                return Err(bad(CHOOSER_OWNED));
            }
            // A refused request leaves the chooser for a corrected one.
            match tab.choosers.get(&id) {
                Some(chooser) if running && chooser.run == run => {
                    if chooser.backend_node_id.is_none() {
                        return Err(bad("This file chooser was not opened by a file input; it \
                                        cannot receive session files."));
                    }
                    if checked.len() > 1 && !chooser.multiple {
                        return Err(bad("This file chooser accepts only one file."));
                    }
                }
                _ => return Err(bad(CHOOSER_GONE)),
            }
            tab.choosers.remove(&id).ok_or_else(|| bad(CHOOSER_GONE))?
        };
        let backend = chooser.backend_node_id.ok_or_else(|| bad(CHOOSER_GONE))?;
        let document = || self.top_document(target);
        let initial = document()?;
        if initial.1 != chooser.loader_id {
            return Err(bad(PAGE_CHANGED));
        }
        self.permit_files(&initial.2, &checked)?;
        self.tab_ready(target)?;
        let cdp_session = chooser.cdp_session.as_deref();
        // The input, in an isolated world of the frame of the chooser.
        let made = self
            .cdp(
                target,
                cdp_session,
                "Page.createIsolatedWorld",
                json!({"frameId": chooser.frame_id, "worldName": WORLD_NAME}),
            )
            .map_err(|_| bad(PAGE_CHANGED))?;
        let context = made["executionContextId"]
            .as_i64()
            .ok_or_else(|| bad(PAGE_CHANGED))?;
        let resolved = self
            .cdp(
                target,
                cdp_session,
                "DOM.resolveNode",
                json!({"backendNodeId": backend, "executionContextId": context}),
            )
            .map_err(|_| bad(PAGE_CHANGED))?;
        let object_id = resolved
            .pointer("/object/objectId")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(PAGE_CHANGED))?
            .to_owned();
        let applied = (|| -> Result<(), OpError> {
            let location = self.cdp(
                target,
                cdp_session,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id, "functionDeclaration": CHOOSER_INPUT,
                    "arguments": [{"value": checked.len()}], "returnByValue": true,
                }),
            )?;
            if !location["exceptionDetails"].is_null() {
                return Err(bad(exception_text(&location["exceptionDetails"])));
            }
            let href = location
                .pointer("/result/value/0")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("The file input's page is unavailable."))?;
            let origin = location
                .pointer("/result/value/1")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // The frame of the input is judged at the address it shows.
            let destination = upload_destination(href, origin, &initial.2)?;
            if destination != initial.2 {
                self.permit(OpClass::Modify, &destination)?;
            }
            if self.env.cancel.is_cancelled() {
                return Err(OpError::aborted());
            }
            if document()? != initial {
                return Err(bad(PAGE_CHANGED));
            }
            let handles = self.open_files(&checked)?;
            let assigned =
                self.assign_files(target, cdp_session, &object_id, href, origin, &checked);
            drop(handles);
            assigned
        })();
        self.release(target, cdp_session, &object_id);
        applied?;
        value(Value::Null)
    }

    // ------------------------------------------------------------ output

    fn out(&mut self, a: &Value) -> Handled {
        for part in a["parts"].as_array().into_iter().flatten() {
            if let Some(piece) = part.as_str() {
                self.output.text(piece);
            }
        }
        value(Value::Null)
    }

    fn tab_activate(&mut self, a: &Value) -> Handled {
        if let Some(target_id) = a["t"].as_str() {
            let mut state = self.session.lock();
            if state.visible_tab(target_id) && state.active.as_deref() != Some(target_id) {
                state.active = Some(target_id.to_owned());
                state.dirty = true;
            }
        }
        value(Value::Null)
    }

    /// An image `display` was given, made no larger than a model takes it
    /// (docs/CEF_R5_CONTEXT.md, 2.4). `None` for an image that is small
    /// enough, and for one that could not be made smaller: that one stays
    /// as it is.
    fn smaller(&self, bytes: &[u8], format: &str) -> Option<Vec<u8>> {
        let limits = ImageLimits::MODEL;
        let (_, width, height) = image_info(bytes)?;
        if limits.fits(width, height, bytes.len())
            || u64::from(width) * u64::from(height) > MAX_SCALED_INPUT_PIXELS
        {
            return None;
        }
        let scaled = self
            .host
            .scale_image(
                bytes,
                &format!("image/{format}"),
                &limits,
                Some(self.env.cancel),
            )
            .ok()?;
        let (_, width, height) = image_info(&scaled.bytes)?;
        limits
            .fits(width, height, scaled.bytes.len())
            .then_some(scaled.bytes)
    }

    /// `display(image)`: the image is saved to the `tmp` folder of the
    /// session and goes into the result after a line that names the file.
    fn display(&mut self, a: &Value) -> Handled {
        let invalid = || OpError::new(DISPLAY_INVALID);
        let data = a["data"].as_str().ok_or_else(invalid)?;
        if data.len() > MAX_DISPLAY_BYTES / 3 * 4 + 4 {
            return Err(OpError::new("display(): the image is too large."));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(data))
            .map_err(|_| invalid())?;
        // What the bytes are decides, not what the message says.
        let format = image_format(&bytes).ok_or_else(invalid)?;
        let (bytes, format) = match self.smaller(&bytes, format) {
            Some(smaller) => {
                let format = image_format(&smaller).unwrap_or("jpeg");
                (smaller, format)
            }
            None => (bytes, format),
        };
        let relative = format!(
            "{TMP_DIR}/repl-display-{}.{}",
            short_id(self.env.ids),
            image_extension(format)
        );
        let saved = fs::create_dir_all(self.env.session_dir.join(TMP_DIR))
            .and_then(|()| fs::write(self.env.session_dir.join(&relative), &bytes));
        if let Err(error) = saved {
            return Err(OpError::new(format!(
                "display(): the image could not be saved: {error}"
            )));
        }
        self.output
            .text(format!("Displayed image saved to: {relative} [{format}]"));
        self.output
            .image(relative.clone(), format!("image/{format}"), bytes.len());
        value(json!({"path": relative, "format": format}))
    }

    fn snap_swap(&mut self, a: &Value) -> Handled {
        let target_id = self.target(a)?;
        let record = SnapshotRecord {
            key: text(a, "key")?.to_owned(),
            url: text(a, "url")?.to_owned(),
            tree: text(a, "tree")?.to_owned(),
        };
        let mut state = self.session.lock();
        let tab = state
            .tab_mut(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?;
        let previous = tab.record.last_snapshot.replace(record);
        state.dirty = true;
        value(match previous {
            Some(previous) => {
                json!({"key": previous.key, "url": previous.url, "tree": previous.tree})
            }
            None => Value::Null,
        })
    }

    // ------------------------------------------------------------ navigation

    /// An address the agent may not go to: a page of Naru or of the browser
    /// itself, the internal API, an OAuth callback (docs/CEF_R3_REPL.md, 7).
    fn guard(url: &str) -> Result<(), OpError> {
        if policy::allowed_agent_url(url) {
            Ok(())
        } else {
            Err(OpError::new(navigation_refused(url)))
        }
    }

    /// The navigation of this tab the guard cancelled since `since`.
    fn blocked_since(&self, target_id: &str, since: Instant) -> Option<String> {
        self.session
            .lock()
            .blocked
            .get(target_id)
            .filter(|(_, at)| *at >= since)
            .map(|(url, _)| url.clone())
    }

    /// After a change of the main document: frames are forgotten and input
    /// needs focus emulation switched off and on.
    fn after_navigation(&self, target_id: &str) {
        if let Some(tab) = self.session.lock().tab_mut(target_id) {
            tab.document_changed();
        }
        let _ = self.refresh_focus(target_id);
    }

    fn page_navigate(&mut self, a: &Value) -> Handled {
        let url = text(a, "url")?;
        let timeout = optional_number(a, "timeout", 0.0, 600_000.0, DEFAULT_NAVIGATION_MS as f64)?;
        Self::guard(url)?;
        let target_id = self.tab_for(a, OpClass::Modify)?;
        // The page the agent goes to is judged as well as the one it
        // leaves.
        self.permit(OpClass::Modify, url)?;
        let started = Instant::now();
        let answer = self
            .cdp_within(
                target_id,
                None,
                "Page.navigate",
                json!({"url": url}),
                Duration::from_millis(timeout.max(1.0) as u64),
            )
            .map_err(|error| {
                if error.name == TIMEOUT {
                    OpError::named(
                        TIMEOUT,
                        format!(
                            "page.goto: Timeout {timeout}ms exceeded waiting for the navigation \
                             to commit at {url}"
                        ),
                    )
                } else {
                    error
                }
            })?;
        if let Some(refused) = self.blocked_since(target_id, started) {
            return Err(OpError::new(navigation_refused(&refused)));
        }
        if let Some(failure) = answer["errorText"].as_str().filter(|text| !text.is_empty()) {
            return value(json!({"errorText": failure}));
        }
        // A navigation inside the document (a hash) keeps the document.
        if !answer["loaderId"].is_null() {
            self.after_navigation(target_id);
        }
        let committed = self.current_url(target_id)?;
        value(json!({"url": if committed.is_empty() { url } else { &committed }}))
    }

    fn page_history(&mut self, a: &Value) -> Handled {
        let delta = match a["delta"].as_i64() {
            Some(delta @ (-1 | 1)) => delta,
            _ => return Err(bad("delta must be -1 or 1")),
        };
        let target_id = self.tab_for(a, OpClass::Modify)?;
        let history = self.cdp(target_id, None, "Page.getNavigationHistory", json!({}))?;
        let index = history["currentIndex"].as_i64().unwrap_or(0) + delta;
        let entry = usize::try_from(index)
            .ok()
            .and_then(|index| history["entries"].get(index));
        let Some(entry) = entry else {
            return value(json!({"none": true}));
        };
        let url = entry["url"].as_str().unwrap_or_default().to_owned();
        Self::guard(&url)?;
        self.permit(OpClass::Modify, &url)?;
        self.cdp(
            target_id,
            None,
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry["id"]}),
        )?;
        self.after_navigation(target_id);
        value(json!({"url": url}))
    }

    fn page_reload(&mut self, a: &Value) -> Handled {
        let target_id = self.tab_for(a, OpClass::Modify)?;
        self.cdp(target_id, None, "Page.reload", json!({}))?;
        self.after_navigation(target_id);
        value(json!({"url": self.current_url(target_id)?}))
    }

    // ------------------------------------------------------------ scripts

    /// The one way code of the model runs in a page
    /// (cef-host/repl/OPS.md, 6.4).
    fn page_evaluate(&mut self, a: &Value) -> Handled {
        let key = frame_key(a)?;
        let user_gesture = a["userGesture"].as_bool().unwrap_or(false);
        let failed = |details: &Value| {
            OpError::new(format!("Evaluation failed: {}", exception_text(details)))
        };
        if !a["chain"].is_null() {
            let chain = &a["chain"];
            if !chain.is_array() {
                return Err(bad("chain must be an array"));
            }
            let source = text(a, "fn")?;
            let name = if a["all"].as_bool().unwrap_or(false) {
                "evaluateAll"
            } else {
                "evaluate"
            };
            let declaration = format!(
                "function(chain, arg){{return globalThis.__naruHelper.{name}(chain, ({source}), arg)}}"
            );
            let argument = match a.get("arg") {
                Some(argument) if !argument.is_null() => json!({"value": argument}),
                _ => json!({}),
            };
            let target_id = self.tab_for(a, OpClass::Modify)?;
            let raw = self.in_frame(target_id, key, |world| {
                let answer = self.call_in_world(
                    target_id,
                    world,
                    &declaration,
                    json!([{"value": chain}, argument]),
                    user_gesture,
                )?;
                if !answer["exceptionDetails"].is_null() {
                    return Err(failed(&answer["exceptionDetails"]));
                }
                answer
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        OpError::new("Evaluation failed: the page helper returned nothing")
                    })
            })?;
            return Ok(Reply::Raw(raw));
        }

        let expression = match optional_text(a, "fn")? {
            Some(source) => {
                let argument = match a.get("arg") {
                    Some(argument) if !argument.is_null() => argument.to_string(),
                    _ => String::new(),
                };
                format!("({source})({argument})")
            }
            None => text(a, "expr")?.to_owned(),
        };
        let isolated = match a["world"].as_str() {
            None | Some("main") => false,
            Some("isolated") => true,
            Some(_) => return Err(bad("world must be \"main\" or \"isolated\"")),
        };
        let target_id = self.tab_for(a, OpClass::Modify)?;
        let evaluate = |context: Option<i64>| {
            let mut params = json!({
                "expression": expression, "awaitPromise": true, "returnByValue": true,
                "userGesture": user_gesture,
            });
            if let Some(context) = context {
                params["contextId"] = json!(context);
            }
            self.cdp(target_id, None, "Runtime.evaluate", params)
        };
        let answer = if isolated {
            self.in_frame(target_id, "", |world| evaluate(Some(world.context)))
        } else {
            evaluate(None)
        }
        .map_err(|error| {
            // A value that cannot be given back is a failure of the
            // evaluation, not of the host.
            if error.name == "Error" {
                OpError::new(format!("Evaluation failed: {}", error.message))
            } else {
                error
            }
        })?;
        if !answer["exceptionDetails"].is_null() {
            return Err(failed(&answer["exceptionDetails"]));
        }
        value(match answer.pointer("/result/value") {
            Some(result) => json!({"v": result}),
            None => json!({}),
        })
    }

    // ------------------------------------------------------------ capture

    fn page_screenshot(&mut self, a: &Value) -> Handled {
        let format = match a["type"].as_str().unwrap_or("png") {
            format @ ("png" | "jpeg" | "webp") => format,
            _ => return Err(bad("type must be png, jpeg or webp")),
        };
        let full_page = a["fullPage"].as_bool().unwrap_or(false);
        let limit = Duration::from_millis(optional_number(
            a,
            "timeout",
            1.0,
            600_000.0,
            self.host.options().command_timeout.as_millis() as f64,
        )? as u64);
        let mut params = json!({"format": format});
        if format != "png" && !a["quality"].is_null() {
            params["quality"] = json!(number(a, "quality", 0.0, 100.0)? as u64);
        }
        if !a["clip"].is_null() {
            let clip = &a["clip"];
            let side = MAX_SCREENSHOT_SIDE;
            params["clip"] = json!({
                "x": number(clip, "x", -1e7, 1e7)?,
                "y": number(clip, "y", -1e7, 1e7)?,
                "width": number(clip, "width", 1.0, side)?,
                "height": number(clip, "height", 1.0, side)?,
                "scale": 1,
            });
        }
        // Where the file goes is settled, and judged, before anything is
        // captured.
        let save_to = match optional_text(a, "path")? {
            Some(raw) => Some(self.screenshot_path(raw)?),
            None => None,
        };
        let target_id = self.tab_for(a, OpClass::Read)?;
        if full_page {
            params["captureBeyondViewport"] = json!(true);
            if params["clip"].is_null() {
                // The whole page, as far as one texture reaches.
                let metrics = self.cdp(target_id, None, "Page.getLayoutMetrics", json!({}))?;
                let size = &metrics["cssContentSize"];
                params["clip"] = json!({
                    "x": 0, "y": 0,
                    "width": size["width"].as_f64().unwrap_or(0.0).clamp(1.0, MAX_SCREENSHOT_SIDE),
                    "height": size["height"].as_f64().unwrap_or(0.0).clamp(1.0, MAX_SCREENSHOT_SIDE),
                    "scale": 1,
                });
            }
        }
        let shot = self.cdp_within(target_id, None, "Page.captureScreenshot", params, limit)?;
        let data = shot["data"]
            .as_str()
            .ok_or_else(|| OpError::new("The page did not return a screenshot."))?;
        let mut reply = json!({"data": data, "mime": format!("image/{format}")});
        if let Some((path, shown)) = save_to {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| OpError::new("The screenshot could not be decoded."))?;
            let written = path
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&path, bytes));
            if let Err(error) = written {
                return Err(OpError::new(format!(
                    "page.screenshot: the file could not be written: {error}"
                )));
            }
            if let Some(relative) = paths::session_relative(&path, self.env.session_dir) {
                let artifact = relative.split_once('/').is_some_and(|(dir, _)| {
                    if cfg!(windows) {
                        dir.eq_ignore_ascii_case("artifacts")
                    } else {
                        dir == "artifacts"
                    }
                });
                if artifact && !self.artifacts.contains(&relative) {
                    self.artifacts.push(relative);
                }
            }
            reply["path"] = json!(shown.to_string_lossy());
        }
        value(reply)
    }

    /// The file a screenshot is saved to: inside the folder of the session,
    /// and writable for the session (Naru runtime specification, 3.12).
    ///
    /// Returns the real path the file is written to and the path the model
    /// is told.
    fn screenshot_path(&self, raw: &str) -> Result<(PathBuf, PathBuf), OpError> {
        // A file of the session only: `~` names nothing here.
        let resolved = paths::resolve(
            raw,
            self.env.session_dir,
            self.env.cwd,
            &crate::agent_rt::permission::NO_KNOWN_FOLDERS,
        )
        .map_err(|error| OpError::new(error.to_string()))?;
        if !paths::is_within(&resolved.real, &paths::real_path(self.env.session_dir)) {
            return Err(OpError::new(format!(
                "page.screenshot: \"{raw}\" is outside the session folder. Save screenshots \
                 below tmp/ or artifacts/."
            )));
        }
        let request = PermissionRequest::File {
            op: FileOp::Write,
            path: &resolved.real,
        };
        self.permitted(&request, &resolved.display)?;
        Ok((resolved.real, resolved.display))
    }

    fn page_console(&mut self, a: &Value) -> Handled {
        let target_id = self.target(a)?;
        let mut state = self.session.lock();
        let tab = state
            .tab_mut(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?;
        if a["clear"].as_bool().unwrap_or(false) {
            tab.console.clear();
            return value(json!({}));
        }
        value(Value::Array(tab.console.iter().cloned().collect()))
    }

    // ------------------------------------------------------------ input

    /// The tab and the point of an input operation in page coordinates.
    fn input_point<'a>(&self, a: &'a Value) -> Result<(&'a str, f64, f64), OpError> {
        let key = frame_key(a)?;
        let (x, y) = (number(a, "x", -1e7, 1e7)?, number(a, "y", -1e7, 1e7)?);
        let target_id = self.tab_for(a, OpClass::Modify)?;
        let (left, top) = self.origin(target_id, key, 0)?;
        self.refresh_focus(target_id)?;
        Ok((target_id, x + left, y + top))
    }

    fn input_mouse(&mut self, a: &Value) -> Handled {
        let kind = a["type"].as_str().unwrap_or_default();
        if !matches!(kind, "move" | "down" | "up" | "click" | "wheel") {
            return Err(bad(format!("Unknown mouse action: {kind}")));
        }
        let button = match a["button"].as_str().unwrap_or("left") {
            button @ ("left" | "right" | "middle" | "back" | "forward") => button,
            _ => return Err(bad("button must be left, right or middle")),
        };
        let clicks = optional_number(a, "clickCount", 1.0, 3.0, 1.0)? as u64;
        let modifiers = optional_number(a, "modifiers", 0.0, 15.0, 0.0)? as u64;
        let delay = optional_number(a, "delay", 0.0, 5_000.0, 0.0)? as u64;
        let (delta_x, delta_y) = (
            optional_number(a, "deltaX", -1e6, 1e6, 0.0)?,
            optional_number(a, "deltaY", -1e6, 1e6, 0.0)?,
        );
        let (target_id, x, y) = self.input_point(a)?;
        let event = |kind: &str, extra: Value| {
            let mut params = json!({"type": kind, "x": x, "y": y, "modifiers": modifiers});
            if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
                params.extend(extra.clone());
            }
            params
        };
        let send = |params: Value| self.cdp(target_id, None, "Input.dispatchMouseEvent", params);
        // The answer to a move may come late on a tab in the background;
        // the move itself has been taken by then.
        let moved = || match self.cdp_within(
            target_id,
            None,
            "Input.dispatchMouseEvent",
            event("mouseMoved", json!({})),
            MOUSE_MOVE_WAIT,
        ) {
            Err(error) if error.name != TIMEOUT => Err(error),
            _ => Ok(()),
        };
        let pressed = |count: u64| {
            event(
                "mousePressed",
                json!({"button": button, "buttons": 1, "clickCount": count}),
            )
        };
        let released = |count: u64| {
            event(
                "mouseReleased",
                json!({"button": button, "buttons": 0, "clickCount": count}),
            )
        };
        match kind {
            "move" => moved()?,
            "down" => drop(send(pressed(clicks))?),
            "up" => drop(send(released(clicks))?),
            "wheel" => drop(send(event(
                "mouseWheel",
                json!({"deltaX": delta_x, "deltaY": delta_y}),
            ))?),
            _ => {
                moved()?;
                for count in 1..=clicks {
                    send(pressed(count))?;
                    if delay > 0 {
                        self.pause(delay);
                    }
                    send(released(count))?;
                }
            }
        }
        value(json!({}))
    }

    fn input_keys(&mut self, a: &Value) -> Handled {
        let sequence = a["seq"]
            .as_array()
            .filter(|sequence| sequence.len() <= MAX_KEY_EVENTS)
            .ok_or_else(|| {
                bad(format!(
                    "seq must be an array of at most {MAX_KEY_EVENTS} key events"
                ))
            })?;
        let delay = optional_number(a, "delay", 0.0, 5_000.0, 0.0)? as u64;
        let mut events = Vec::with_capacity(sequence.len());
        for event in sequence {
            let kind = match event["type"].as_str() {
                Some(kind @ ("keyDown" | "rawKeyDown" | "keyUp")) => kind,
                _ => return Err(bad("a key event must be keyDown, rawKeyDown or keyUp")),
            };
            let short = |name: &str| {
                event[name]
                    .as_str()
                    .filter(|text| text.len() <= 64)
                    .ok_or_else(|| bad(format!("{name} of a key event must be a short string")))
            };
            let code = optional_number(event, "vk", 0.0, 65_535.0, 0.0)? as u64;
            let mut params = json!({
                "type": kind, "key": short("key")?, "code": short("code")?,
                "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code,
                "modifiers": optional_number(event, "modifiers", 0.0, 15.0, 0.0)? as u64,
                "location": optional_number(event, "location", 0.0, 3.0, 0.0)? as u64,
            });
            if !event["text"].is_null() {
                let typed = short("text")?;
                params["text"] = json!(typed);
                params["unmodifiedText"] = json!(typed);
            }
            events.push((kind != "keyUp", params));
        }
        let target_id = self.tab_for(a, OpClass::Modify)?;
        self.refresh_focus(target_id)?;
        for (is_down, params) in events {
            self.cdp(target_id, None, "Input.dispatchKeyEvent", params)?;
            if delay > 0 && is_down {
                self.pause(delay);
            }
        }
        value(json!({}))
    }

    fn input_text(&mut self, a: &Value) -> Handled {
        let typed = text(a, "text")?;
        let target_id = self.tab_for(a, OpClass::Modify)?;
        self.refresh_focus(target_id)?;
        self.cdp(target_id, None, "Input.insertText", json!({"text": typed}))?;
        value(json!({}))
    }

    fn input_tap(&mut self, a: &Value) -> Handled {
        let modifiers = optional_number(a, "modifiers", 0.0, 15.0, 0.0)? as u64;
        let (target_id, x, y) = self.input_point(a)?;
        let touch = |kind: &str, points: Value| {
            self.cdp(
                target_id,
                None,
                "Input.dispatchTouchEvent",
                json!({"type": kind, "touchPoints": points, "modifiers": modifiers}),
            )
        };
        let tapped = touch("touchStart", json!([{"x": x, "y": y}]))
            .and_then(|_| touch("touchEnd", json!([])));
        if tapped.is_err() {
            // No touch input on this page: a click at the same point.
            for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
                self.cdp(
                    target_id,
                    None,
                    "Input.dispatchMouseEvent",
                    json!({"type": kind, "x": x, "y": y, "modifiers": modifiers,
                        "button": "left", "buttons": buttons, "clickCount": 1}),
                )?;
            }
        }
        value(json!({}))
    }

    // ------------------------------------------------------------ tab table

    fn list_open_tabs(&self) -> Result<Vec<Value>, OpError> {
        let listed = self.host.ask(
            "list_tabs",
            self.budget(self.host.options().command_timeout),
            Some(self.env.cancel),
            |id| self.engine.list_tabs(id),
        )?;
        Ok(listed["tabs"].as_array().cloned().unwrap_or_default())
    }

    /// `listBrowserTabs()`: the tabs of the user the agent could work with.
    /// Pages of the browser itself (its new tab page, its settings, the
    /// screens of Naru) cannot be attached and are not listed.
    fn tabs_list(&mut self) -> Handled {
        let open = self.list_open_tabs()?;
        let state = self.session.lock();
        let tabs = open
            .into_iter()
            .filter(|tab| {
                tab["targetId"]
                    .as_str()
                    .is_some_and(|target_id| state.allows_tab(target_id))
                    && policy::allowed_agent_url(tab["url"].as_str().unwrap_or_default())
            })
            .collect();
        value(Value::Array(tabs))
    }

    /// `openTab(url)`: a new tab in the background, owned by the agent
    /// (Naru runtime specification, 3.7).
    fn tabs_open(&mut self, a: &Value) -> Handled {
        let url = text(a, "url")?;
        Self::guard(url)?;
        self.permit(OpClass::Modify, url)?;
        // The tab the new one is opened next to: the one the prelude
        // names, else the active tab of the session.
        let anchor = {
            let state = self.session.lock();
            a["anchor"]
                .as_str()
                .filter(|anchor| state.visible_tab(anchor))
                .map(str::to_owned)
                .or_else(|| {
                    state
                        .active
                        .clone()
                        .filter(|active| state.visible_tab(active))
                })
        };
        let opened = self.host.ask(
            "open_tab",
            self.budget(self.host.options().command_timeout),
            Some(self.env.cancel),
            |id| self.engine.open_tab(id, anchor.as_deref()),
        )?;
        let record = new_record(&opened["tab"], TabOwnership::Owned, TabSource::OpenTab)
            .ok_or_else(|| OpError::new("The browser did not report the new tab."))?;
        let target_id = record.target_id.clone();
        {
            let mut state = self.session.lock();
            state.tabs.push(TabEntry::new(record));
            state.active = Some(target_id.clone());
            state.dirty = true;
        }
        self.host.refresh_watch(&target_id);

        // From here on a failure closes the tab again.
        let finished = (|| {
            self.tab_ready(&target_id)?;
            // The tab group of the agent: missing it is a warning, nothing
            // more.
            let warning = self
                .host
                .ask(
                    "group_tab",
                    self.budget(self.host.options().group_timeout),
                    Some(self.env.cancel),
                    |id| self.engine.group_tab(id, &target_id),
                )
                .err()
                .map(|error| {
                    format!(
                        "The new tab could not be put into the agent tab group: {}",
                        error.message
                    )
                });
            let started = Instant::now();
            let answer = self.cdp(&target_id, None, "Page.navigate", json!({"url": url}))?;
            if let Some(refused) = self.blocked_since(&target_id, started) {
                return Err(OpError::new(navigation_refused(&refused)));
            }
            if let Some(failure) = answer["errorText"].as_str().filter(|text| !text.is_empty()) {
                return Err(OpError::new(format!("openTab: {failure} at {url}")));
            }
            self.after_navigation(&target_id);
            Ok(warning)
        })();
        match finished {
            Ok(warning) => {
                let state = self.session.lock();
                let tab = state
                    .tab(&target_id)
                    .ok_or_else(|| OpError::named(super::TAB_CLOSED, "The new tab was closed."))?;
                let mut reply = json!({"tab": tab.to_prelude()});
                if let Some(warning) = warning {
                    reply["warning"] = json!(warning);
                }
                value(reply)
            }
            Err(error) => {
                if self.session.lock().remove_tab(&target_id).is_some() {
                    self.engine.close_tab(&target_id);
                }
                self.host.refresh_watch(&target_id);
                Err(error)
            }
        }
    }

    /// `closeTab(tab)`: a tab of the agent is closed, a tab of the user is
    /// only let go.
    fn tabs_close(&mut self, a: &Value) -> Handled {
        let target_id = self.target(a)?;
        // Out of the table first: the closing that follows is the agent's
        // own and nobody is told about it.
        let Some(tab) = self.session.lock().remove_tab(target_id) else {
            return Err(OpError::not_tracked(target_id));
        };
        let owned = tab.record.ownership == TabOwnership::Owned;
        if owned {
            self.engine.close_tab(target_id);
        } else if tab.focus_on {
            self.post(
                target_id,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": false}),
            );
        }
        self.host.refresh_watch(target_id);
        value(json!({"detached": !owned}))
    }

    /// Takes a tab of the user into the session as a borrowed one.
    fn attach(&mut self, tab: &Value) -> Handled {
        let target_id = tab["targetId"].as_str().unwrap_or_default();
        if !self.session.lock().allows_tab(target_id) {
            return Err(OpError::named(
                PERMISSION_DENIED,
                "This browser tab was not attached to the current request.",
            ));
        }
        // Check the live address even when the session already tracks a tab.
        let url = tab["url"].as_str().unwrap_or_default();
        if !policy::allowed_agent_url(url) {
            return Err(OpError::new(format!(
                "Tab {target_id} shows a page of the browser itself and cannot be attached."
            )));
        }
        if !self.session.lock().tracks(target_id) {
            let record = new_record(tab, TabOwnership::Borrowed, TabSource::Attachment)
                .ok_or_else(|| OpError::new("The browser did not report the tab."))?;
            let mut state = self.session.lock();
            state.tabs.push(TabEntry::new(record));
            state.dirty = true;
        }
        {
            let mut state = self.session.lock();
            state.active = Some(target_id.to_owned());
            state.dirty = true;
        }
        self.host.refresh_watch(target_id);
        if let Err(error) = self.tab_ready(target_id) {
            self.session.lock().remove_tab(target_id);
            self.host.refresh_watch(target_id);
            return Err(error);
        }
        let state = self.session.lock();
        let tab = state
            .tab(target_id)
            .ok_or_else(|| OpError::not_tracked(target_id))?;
        value(json!({"tab": tab.to_prelude()}))
    }

    fn tabs_attach(&mut self, a: &Value) -> Handled {
        let target_id = text(a, "targetId")?;
        if !self.session.lock().allows_tab(target_id) {
            return Err(OpError::named(
                PERMISSION_DENIED,
                "This browser tab was not attached to the current request.",
            ));
        }
        let open = self.list_open_tabs()?;
        let Some(tab) = open
            .iter()
            .find(|tab| tab["targetId"].as_str() == Some(target_id))
        else {
            // The tabs of this profile are the only ones there are.
            return Err(OpError::new(format!(
                "Tab {target_id} belongs to a different browser profile."
            )));
        };
        self.attach(tab)
    }

    fn tabs_attach_active(&mut self) -> Handled {
        let open = self.list_open_tabs()?;
        let Some(tab) = open.iter().find(|tab| {
            tab["active"] == true
                && tab["targetId"]
                    .as_str()
                    .is_some_and(|target_id| self.session.lock().allows_tab(target_id))
        }) else {
            return Err(OpError::new(
                "No active browser tab is available to attach.",
            ));
        };
        self.attach(tab)
    }
}
