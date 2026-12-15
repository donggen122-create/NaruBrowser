use super::*;
use naru_browser::settings_controls::{
    self as controls, CookiePolicy, DeveloperPatch, Family, Request as Setting,
};
use serde_json::{json, Value as Json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(super) enum Action {
    Settings(Setting),
    Search(controls::NewtabSearch),
    Navigate(controls::NewtabNavigate),
}

impl Action {
    fn requires_normal_tab(&self) -> bool {
        use Setting::*;
        matches!(self, Self::Navigate(_) | Self::Settings(
            OpenPage { .. } | GetDefaultZoom {} | SetDefaultZoom { .. }
                | GetDefaultFontSize {} | SetDefaultFontSize { .. }
                | ListSitePermissions {} | SetSitePermission { .. }
        ))
    }
}

pub(super) fn plan(
    method: &str,
    path: &str,
    query: &str,
    context: RequestContext<'_>,
    body: Result<Vec<u8>, BodyFault>,
) -> Plan {
    if !context.allows(path) || !query.is_empty() {
        return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
    }
    if method == "OPTIONS" {
        return Plan::Ready(Reply::new(204, "No Content", ""));
    }
    if method != "POST" {
        return Plan::Ready(Reply::error(
            405,
            "Method Not Allowed",
            "method_not_allowed",
        ));
    }
    let bytes = match body {
        Ok(bytes) if bytes.len() <= controls::BODY_LIMIT => bytes,
        Err(BodyFault::Unreadable) => {
            return Plan::Ready(Reply::error(400, "Bad Request", "unreadable_body"))
        }
        _ => return Plan::Ready(Reply::error(413, "Payload Too Large", "body_too_large")),
    };
    if bytes.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
        return Plan::Ready(Reply::error(400, "Bad Request", "invalid_request"));
    }
    let action = match path {
        SETTINGS_CONTROLS_PATH => serde_json::from_slice(&bytes).map(Action::Settings),
        NEWTAB_NAVIGATE_PATH => serde_json::from_slice(&bytes).map(Action::Navigate),
        _ => serde_json::from_slice(&bytes).map(Action::Search),
    };
    match (action, context.browser_id, context.document_frame_id) {
        (Ok(request), Some(browser_id), Some(id)) => Plan::SettingsControl {
            browser_id,
            frame_id: id.into(),
            request,
        },
        _ => Plan::Ready(Reply::error(400, "Bad Request", "invalid_request")),
    }
}

pub(super) fn start(
    id: i32,
    frame_id: String,
    request: Action,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    let (slot, callback, cancelled) = (slot.clone(), callback.clone(), cancelled.clone());
    crate::ui_thread::post(move || {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let expected = match &request {
            Action::Settings(_) => "settings.html",
            Action::Search(_) | Action::Navigate(_) => "newtab.html",
        };
        let document = format!("{}/{expected}", config::shell_origin());
        let context = crate::tabs::browser(id)
            .filter(|b| {
                b.is_valid() != 0
                    && (!request.requires_normal_tab() || crate::frame::normal_content_tab_owner(id).is_some())
                    && !crate::tabs::is_off_the_record(b)
                    && !crate::frame::is_browser_closing(id)
                    && crate::frame::window_privacy_for_browser(id) != Some(true)
                    && b.main_frame().is_some_and(|f| {
                        f.is_valid() != 0
                            && f.is_main() != 0
                            && CefString::from(&f.identifier()).to_string() == frame_id
                            && CefString::from(&f.url()).to_string().split('#').next()
                                == Some(document.as_str())
                    })
            })
            .and_then(|b| b.host()?.request_context());
        let reply = match context {
            None => Reply::error(403, "Forbidden", "forbidden_surface"),
            Some(ctx) => match request {
                Action::Search(req) => match crate::frame::resolve_newtab_search_input(&req.text) {
                    Ok(url) => success(json!({"url":url})),
                    Err(err) => Reply::refused(400, "Bad Request", err),
                },
                Action::Navigate(req) => {
                    let beside = req.disposition == controls::NewtabDisposition::Beside;
                    match crate::frame::navigate_newtab_for_caller(id, &req.input, beside) {
                        Ok(result) => success(json!({
                            "window_id": result.window_id, "tab_id": result.tab_id, "url": result.url,
                        })),
                        Err(err) => tab_action_error(err),
                    }
                }
                Action::Settings(req) => {
                    let profile = config::get().profile_dir.clone();
                    let mut cef_state = json!({});
                    match &req {
                        Setting::GetAll {} => {
                            cef_state = language_settings(&ctx);
                            cef_state["third_party_cookies"] = cookie_policy(&ctx);
                        }
                        Setting::GetDeveloperSettings {}
                        | Setting::GetMiniPopup {}
                        | Setting::SetExternalMcpEnabled { .. }
                        | Setting::SetDefaultCliProfile { .. }
                        | Setting::SetSaveSessions { .. }
                        | Setting::SetScreenshotEnabled { .. }
                        | Setting::SetSidebarBookmarks { .. }
                        | Setting::SetSidebarRecentChats { .. }
                        | Setting::SetTabSwitchOrder { .. }
                        | Setting::SetNewTabPosition { .. }
                        | Setting::SetMiniPopupEnabled { .. } => (),
                        _ => {
                            let reply = process_preference(&ctx, id, req);
                            finish_action(&slot, &callback, &cancelled, reply);
                            return;
                        }
                    }
                    if action_reply_worker(
                        "naru-settings",
                        &slot,
                        &callback,
                        &cancelled,
                        move || process_profile(&profile, req, cef_state),
                    ) {
                        return;
                    }
                    Reply::unavailable()
                }
            },
        };
        finish_action(&slot, &callback, &cancelled, reply);
    })
}

fn success(mut data: Json) -> Reply {
    data["ok"] = true.into();
    Reply::new(200, "OK", data.to_string())
}

fn tab_action_error(error: &'static str) -> Reply {
    match error {
        "forbidden_surface" => Reply::error(403, "Forbidden", error),
        "tab_creation_failed" => Reply::error(409, "Conflict", error),
        _ => Reply::error(400, "Bad Request", error),
    }
}

fn process_preference(ctx: &cef::RequestContext, id: i32, req: Setting) -> Reply {
    use Setting::*;
    match req {
        OpenPage { target } => match crate::frame::open_settings_target_for_caller(id, target) {
            Ok(result) => success(json!({
                "window_id": result.window_id, "tab_id": result.tab_id, "url": result.url,
            })),
            Err(err) => tab_action_error(err),
        },
        GetDefaultZoom {} => success(default_zoom(ctx, id)),
        SetDefaultZoom { percent } => set_default_zoom(ctx, id, percent.into()),
        GetDefaultFontSize {} => success(default_font_size(ctx)),
        SetDefaultFontSize { px } => {
            write_pref(ctx, FONT_SIZE, json!(i32::from(px)), || default_font_size(ctx))
        }
        ListSitePermissions {} => success(json!({"rules": crate::frame_dialogs::list_site_permissions()})),
        SetSitePermission { origin, permission, decision } => {
            if naru_browser::browser_site_perms::normalize_web_origin(&origin).is_err() {
                return Reply::error(400, "Bad Request", "invalid_origin");
            }
            match crate::frame_dialogs::set_normal_site_permission(&origin, permission.into(), decision) {
                Ok(rules) => success(json!({"rules": rules})),
                Err(err) => Reply::refused(409, "Conflict", &err),
            }
        }
        GetLanguageSettings {} => success(language_settings(ctx)),
        SetPreferredLanguages { value } => set_languages(ctx, value),
        SetSpellcheckEnabled { value } => {
            let state = spellcheck(ctx);
            if state["supported"] != true {
                return failed(state["reason"].as_str().unwrap_or("unsupported"));
            }
            write_pref(ctx, SPELL, json!(value), || language_settings(ctx))
        }
        GetCookiePolicy {} => success(json!({"third_party_cookies":cookie_policy(ctx)})),
        SetThirdPartyCookies { value } => {
            let mode = match value {
                CookiePolicy::Allow => 2,
                CookiePolicy::BlockAll => 1,
            };
            if let Err(reason) = cookie_value(ctx) {
                return failed(reason);
            }
            write_pref(
                ctx,
                COOKIE,
                json!(mode),
                || json!({"third_party_cookies":cookie_policy(ctx)}),
            )
        }
        _ => Reply::error(400, "Bad Request", "invalid_preference"),
    }
}

fn process_profile(profile: &std::path::Path, req: Setting, mut cef_state: Json) -> Reply {
    use Setting::*;
    let settings = |policy| -> Result<Json, String> { Ok(json!({"settings":policy})) };
    let result = match req {
        GetAll {} => (|| {
            cef_state["settings"] = json!(controls::read(profile)?);
            let dev = developer(profile)?;
            let mini = mini_popup(profile)?;
            if let Some(fields) = cef_state.as_object_mut() {
                for source in [&dev, &mini] {
                    if let Some(data) = source.as_object() {
                        fields.extend(data.clone());
                    }
                }
            }
            Ok(cef_state)
        })(),
        GetMiniPopup {} => mini_popup(profile),
        GetDeveloperSettings {} => developer(profile),
        SetExternalMcpEnabled { value } => Family::of(profile)
            .and_then(|f| f.set_developer_setting(DeveloperPatch::ExternalMcpEnabled(value)))
            .and_then(|_| developer(profile)),
        SetDefaultCliProfile { value } => Family::of(profile)
            .and_then(|f| f.set_developer_setting(DeveloperPatch::DefaultCliProfile(&value)))
            .and_then(|_| developer(profile)),
        SetMiniPopupEnabled { value } => {
            crate::shortcuts::set_mini_enabled(profile, value).and_then(|_| mini_popup(profile))
        }
        patch => {
            // Only acquire PROFILE_CONTROLS_LOCK here; SetMiniPopupEnabled takes
            // SHORTCUTS_LOCK -> PROFILE_CONTROLS_LOCK inside shortcuts::set_mini_enabled.
            let _controls_guard = crate::frame::PROFILE_CONTROLS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            controls::update(profile, |s| match patch {
                SetScreenshotEnabled { value } => s.screenshot_enabled = value,
                SetSidebarBookmarks { value } => s.sidebar_bookmarks = value,
                SetSidebarRecentChats { value } => s.sidebar_recent_chats = value,
                SetTabSwitchOrder { value } => s.tab_switch_order = value,
                SetNewTabPosition { value } => s.new_tab_position = value,
                SetSaveSessions { value } => s.save_sessions = value,
                _ => unreachable!(),
            })
            .and_then(|s| {
                crate::frame::set_profile_controls(s.clone());
                settings(s)
            })
        }
    };
    match result {
        Ok(data) => success(data),
        Err(err) => Reply::refused(409, "Conflict", &err),
    }
}

fn developer(profile: &Path) -> Result<Json, String> {
    developer_for_host(profile, std::env::current_exe().ok().as_deref())
}

fn sibling_cli_settings(
    host_exe: &Path,
    family_base: &Path,
) -> Option<(PathBuf, BTreeMap<&'static str, String>)> {
    use naru_browser::agent_rt::paths::{is_reparse_point, verify_no_reparse_chain};

    let bundle = host_exe.parent()?;
    verify_no_reparse_chain(bundle).ok()?;
    verify_no_reparse_chain(family_base).ok()?;
    let family_str = family_base.to_str()?;
    let cli_path = bundle.join("naru-cli.exe");
    let metadata = std::fs::symlink_metadata(&cli_path).ok()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return None;
    }
    let configs = naru_browser::mcp_config::all_configs_with_binding(
        &cli_path,
        Some(naru_browser::mcp_config::McpProfileBinding::Family(
            family_str,
        )),
    )
    .ok()?;
    Some((cli_path, configs))
}

fn developer_for_host(profile: &Path, host_exe: Option<&Path>) -> Result<Json, String> {
    let family = Family::of(profile)?;
    let options = family.developer_profile_options()?;
    let prefs = options.settings;
    let family_base = family
        .member_for_read(Some(naru_browser::profile_family::DEFAULT_ID))
        .ok()
        .map(|(_, dir)| dir);
    let (cli_path, configs) = host_exe
        .zip(family_base.as_deref())
        .and_then(|(exe, base)| sibling_cli_settings(exe, base))
        .unzip();
    Ok(
        json!({"save_sessions":controls::read(profile)?.save_sessions,
        "default_cli_profile":prefs.default_cli_profile, "external_mcp_enabled":prefs.external_mcp_enabled,
        "default_profile_available":options.default_profile_available,
        "cli_path":cli_path, "mcp_configs":configs.unwrap_or_default(),
        "profiles":options.profiles}),
    )
}

fn mini_popup(profile: &std::path::Path) -> Result<Json, String> {
    use naru_browser::shortcut_store::{ShortcutCommand, ShortcutStore};
    let _shortcuts_guard = crate::api::SHORTCUTS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _controls_guard = crate::frame::PROFILE_CONTROLS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = ShortcutStore::load(&profile.join("naru")).map_err(|e| e.to_string())?;
    let chord = store.get_binding(ShortcutCommand::OpenMiniPopup);
    let registered = chord.is_some() && crate::shortcuts::global_binding().as_ref() == chord;
    Ok(
        json!({"global_hotkey_registered":registered,"mini_popup_enabled":controls::read(profile)?.mini_popup_enabled,
        "chord":super::feature_routes::chord_to_json(chord)}),
    )
}

const SELECTED: &str = "intl.selected_languages";
const ACCEPT: &str = "intl.accept_languages";
const FORCED: &str = "intl.forced_languages";
const SPELL: &str = "browser.enable_spellchecking";
const DICTIONARIES: &str = "spellcheck.dictionaries";
const COOKIE: &str = "profile.cookie_controls_mode";
const FONT_SIZE: &str = "webkit.webprefs.default_font_size";
// Language tags offered by this host. Chromium can also supply existing
// choices outside this list; preserve those when the user reorders them.
const LANGUAGES: &str = "af am ar az be bg bn bs ca cs cy da de de-AT de-CH de-DE el en en-AU en-CA en-GB en-IN en-NZ en-US en-ZA eo es es-419 es-AR es-ES es-MX et eu fa fi fil fr fr-CA fr-CH fr-FR ga gl gu he hi hr hu hy id is it ja ka kk km kn ko ky la lo lt lv mk ml mn mr ms mt my nb ne nl nn or pa pl ps pt pt-BR pt-PT ro ru sk sl sq sr sv sw ta te th tr uk ur uz vi zh zh-CN zh-HK zh-TW zu";
type PrefResult<T> = Result<T, &'static str>;

fn read_pref(ctx: &cef::RequestContext, name: &str, ty: ValueType) -> PrefResult<cef::Value> {
    let key = CefString::from(name);
    if ctx.has_preference(Some(&key)) == 0 {
        return Err("unregistered");
    }
    let value = ctx.preference(Some(&key)).ok_or("execution_error")?;
    if value.get_type() != ty {
        return Err("type_mismatch");
    }
    Ok(value)
}

fn preference_support(ctx: &cef::RequestContext, key: &str) -> &'static str {
    let key = CefString::from(key);
    // CEF 156 exposes writability through CanSetPreference.
    if ctx.has_preference(Some(&key)) == 0 {
        "unsupported"
    } else if ctx.can_set_preference(Some(&key)) == 0 {
        "managed"
    } else {
        "supported"
    }
}

fn read_zoom_level(value: &cef::Value) -> PrefResult<f64> {
    let dict = value.dictionary().ok_or("unsupported")?;
    let key = CefString::from(crate::frame::ZOOM_PARTITION);
    let level = match dict.get_type(Some(&key)) {
        ValueType::INVALID => 0.0,
        ValueType::DOUBLE => dict.double(Some(&key)),
        ValueType::INT => f64::from(dict.int(Some(&key))),
        _ => return Err("unsupported"),
    };
    level.is_finite().then_some(level).ok_or("unsupported")
}

fn default_zoom(ctx: &cef::RequestContext, id: i32) -> Json {
    let name = crate::frame::DEFAULT_ZOOM_PREF;
    let level = read_pref(ctx, name, ValueType::DICTIONARY)
        .and_then(|value| read_zoom_level(&value))
        .ok();
    let host_level = crate::frame::active_content_default_zoom(id);
    let support = if level.is_some() && host_level.is_some() {
        preference_support(ctx, name)
    } else {
        "unsupported"
    };
    json!({
        "percent": level.map(crate::frame::display_zoom), "level": level, "host_level": host_level,
        "host_percent": host_level.map(crate::frame::display_zoom),
        "steps": controls::DEFAULT_ZOOM_STEPS, "support": support,
    })
}

fn set_default_zoom(ctx: &cef::RequestContext, id: i32, percent: i32) -> Reply {
    let name = crate::frame::DEFAULT_ZOOM_PREF;
    let support = preference_support(ctx, name);
    if support != "supported" {
        return failed(support);
    }
    let mut previous = match read_pref(ctx, name, ValueType::DICTIONARY) {
        Ok(value) => value,
        Err(reason) => return failed(reason),
    };
    let Some(mut dict) = previous.dictionary().and_then(|dict| dict.copy(0)) else {
        return failed("execution_error");
    };
    let Some(mut value) = value_create() else {
        return failed("execution_error");
    };
    // An explicit 0.0 represents 100% and preserves the other partitions.
    let level = (f64::from(percent) / 100.0).ln() / 1.2_f64.ln();
    let partition = CefString::from(crate::frame::ZOOM_PARTITION);
    let key = CefString::from(name);
    let mut error = CefString::from("-");
    if dict.set_double(Some(&partition), level) == 0
        || value.set_dictionary(Some(&mut dict)) == 0
        || ctx.set_preference(Some(&key), Some(&mut value), Some(&mut error)) == 0
    {
        return failed("execution_error");
    }
    // The active host can report its previous default until the browser restarts.
    let actual = default_zoom(ctx, id);
    let matches = |value: &Json| value.as_f64().is_some_and(|read| (read - level).abs() < 1e-9);
    if matches(&actual["level"]) {
        return success(actual);
    }
    if ctx.set_preference(Some(&key), Some(&mut previous), Some(&mut error)) == 0 {
        return failed("rollback_failed");
    }
    failed("readback_mismatch")
}

fn default_font_size(ctx: &cef::RequestContext) -> Json {
    let size = read_pref(ctx, FONT_SIZE, ValueType::INT).ok().map(|value| value.int());
    let support = if size.is_some() { preference_support(ctx, FONT_SIZE) } else { "unsupported" };
    json!({
        "px": size, "min": controls::DefaultFontSizePx::MIN,
        "max": controls::DefaultFontSizePx::MAX, "support": support,
    })
}
fn strings(ctx: &cef::RequestContext, key: &str) -> PrefResult<Vec<String>> {
    let list = read_pref(ctx, key, ValueType::LIST)?
        .list()
        .ok_or("type_mismatch")?;
    (0..list.size())
        .map(|i| {
            if list.get_type(i) != ValueType::STRING {
                return Err("type_mismatch");
            }
            Ok(CefString::from(&list.string(i)).to_string())
        })
        .collect()
}
fn tags(ctx: &cef::RequestContext, key: &str) -> PrefResult<Vec<String>> {
    Ok(
        CefString::from(&read_pref(ctx, key, ValueType::STRING)?.string())
            .to_string()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}
fn dictionaries(ctx: &cef::RequestContext) -> PrefResult<Vec<String>> {
    let items = strings(ctx, DICTIONARIES)?;
    if !items.iter().any(|v| !v.trim().is_empty()) {
        return Err("no_dictionaries");
    }
    Ok(items)
}
fn status(ctx: &cef::RequestContext, key: &str, value: PrefResult<Json>) -> Json {
    match value {
        Ok(value) if ctx.can_set_preference(Some(&CefString::from(key))) != 0 => {
            json!({"supported":true,"value":value})
        }
        Ok(value) => json!({"supported":false,"reason":"managed","value":value}),
        Err(_) => json!({"supported":false,"reason":"unsupported"}),
    }
}
fn spellcheck(ctx: &cef::RequestContext) -> Json {
    let mut control = status(ctx, SPELL, read_pref(ctx, SPELL, ValueType::BOOL)
        .map(|value| json!(value.bool() != 0)));
    if control["supported"] == true {
        if let Err(reason) = dictionaries(ctx) {
            let reason = if reason == "no_dictionaries" { reason } else { "unsupported" };
            control["supported"] = false.into();
            control["reason"] = reason.into();
        }
    }
    control
}
fn language_settings(ctx: &cef::RequestContext) -> Json {
    let selected = (|| {
        let values = tags(ctx, SELECTED)?;
        let accepted = tags(ctx, ACCEPT)?;
        let forced = strings(ctx, FORCED)?;
        Ok(
            json!({"selected":values,"effective":accepted,"forced":forced,
            "choices":LANGUAGES.split_whitespace().collect::<Vec<_>>()}),
        )
    })();
    json!({"preferred_languages":status(ctx,SELECTED,selected),"spellcheck_enabled":spellcheck(ctx)})
}
fn cookie_value(ctx: &cef::RequestContext) -> PrefResult<Json> {
    match read_pref(ctx, COOKIE, ValueType::INT)?.int() {
        0 | 2 => Ok(json!("allow")),
        1 => Ok(json!("block_all")),
        _ => Err("unsupported_value"),
    }
}
fn cookie_policy(ctx: &cef::RequestContext) -> Json {
    status(ctx, COOKIE, cookie_value(ctx))
}
fn failed(reason: &str) -> Reply {
    Reply::new(
        409,
        "Conflict",
        json!({"ok":false,"supported":false,"reason":reason,"error":reason})
            .to_string(),
    )
}
fn set_languages(ctx: &cef::RequestContext, values: Vec<String>) -> Reply {
    let available = language_settings(ctx);
    let control = &available["preferred_languages"];
    if control["supported"] != true {
        return failed(control["reason"].as_str().unwrap_or("execution_error"));
    }
    let old = control["value"]["selected"].as_array();
    let mut seen = std::collections::HashSet::new();
    if values.is_empty()
        || values.iter().any(|v| {
            v.is_empty()
                || v.contains(',')
                || !seen.insert(v.to_ascii_lowercase())
                || !(LANGUAGES.split_whitespace().any(|s| s == v)
                    || old.is_some_and(|a| a.iter().any(|s| s.as_str() == Some(v))))
        })
    {
        return Reply::error(400, "Bad Request", "invalid_languages");
    }
    let previous = match read_pref(ctx, SELECTED, ValueType::STRING) {
        Ok(v) => v,
        Err(reason) => return failed(reason),
    };
    let response = write_pref(ctx, SELECTED, json!(values.join(",")), || {
        language_settings(ctx)
    });
    if response.status != 200 {
        return response;
    }
    let effective = tags(ctx, ACCEPT);
    let forced = strings(ctx, FORCED);
    if let (Ok(actual), Ok(mut expected)) = (effective, forced) {
        for tag in values {
            if !expected.iter().any(|s| s.eq_ignore_ascii_case(&tag)) {
                expected.push(tag);
            }
        }
        if expected == actual {
            return response;
        }
    }
    let mut original = previous;
    let mut error = CefString::from("-");
    if ctx.set_preference(
        Some(&CefString::from(SELECTED)),
        Some(&mut original),
        Some(&mut error),
    ) == 0
    {
        return failed("rollback_failed");
    }
    failed("readback_mismatch")
}
fn write_pref(
    ctx: &cef::RequestContext,
    name: &str,
    new: Json,
    snapshot: impl FnOnce() -> Json,
) -> Reply {
    let ty = match &new {
        Json::String(_) => ValueType::STRING,
        Json::Bool(_) => ValueType::BOOL,
        _ => ValueType::INT,
    };
    if let Err(reason) = read_pref(ctx, name, ty) {
        return failed(reason);
    }
    let key = CefString::from(name);
    if ctx.can_set_preference(Some(&key)) == 0 {
        return failed("managed");
    }
    let Some(mut value) = value_create() else {
        return failed("execution_error");
    };
    let initialized = match &new {
        Json::String(s) => value.set_string(Some(&CefString::from(s.as_str()))),
        Json::Bool(b) => value.set_bool(i32::from(*b)),
        _ => value.set_int(new.as_i64().unwrap_or_default() as i32),
    };
    let mut error = CefString::from("-");
    if initialized == 0 || ctx.set_preference(Some(&key), Some(&mut value), Some(&mut error)) == 0 {
        return failed("execution_error");
    }
    let read = match read_pref(ctx, name, ty) {
        Ok(v) => v,
        Err(reason) => return failed(reason),
    };
    let actual = match &new {
        Json::String(_) => json!(CefString::from(&read.string()).to_string()),
        Json::Bool(_) => json!(read.bool() != 0),
        _ => json!(read.int()),
    };
    if actual != new {
        return failed("readback_mismatch");
    }
    success(snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_reply_uses_only_a_valid_sibling_cli_for_copy_data() {
        use std::fs;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir()
            .join(format!("naru-cli-settings-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let profile = root.join("Profile");
        fs::create_dir(&profile).unwrap();
        let host = root.join("naru-cef.exe");
        let cli = root.join("naru-cli.exe");
        let fields = |exe: Option<&Path>| {
            let reply = success(developer_for_host(&profile, exe).unwrap());
            assert_eq!(reply.status, 200);
            let body: Json = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(body["ok"], true);
            assert_eq!(body["default_cli_profile"], "last_used");
            assert_eq!(body["save_sessions"], false);
            assert_eq!(body["external_mcp_enabled"], true);
            body
        };
        let unavailable = |exe| {
            let body = fields(exe);
            assert_eq!(body.get("cli_path"), Some(&Json::Null));
            assert_eq!(body["mcp_configs"], json!({}));
        };
        unavailable(None);
        unavailable(Some(&host));
        fs::create_dir(&cli).unwrap();
        unavailable(Some(&host));
        fs::remove_dir(&cli).unwrap();

        fs::write(&cli, b"fixture").unwrap();
        let body = fields(Some(&host));
        assert_eq!(body["cli_path"], json!(cli));
        let configs = body["mcp_configs"].as_object().unwrap();
        assert_eq!(configs.len(), 4);
        for (client, key) in [
            ("generic", "mcpServers"),
            ("claude", "mcpServers"),
            ("codex", "mcp_servers"),
            ("cursor", "mcpServers"),
        ] {
            let expected = json!({(key): {"naru": {"command": cli, "args": ["--profile-family", profile.to_str().unwrap(), "mcp"]}}});
            assert_eq!(configs[client], format!("{expected}\n"));
        }
        let invalid = root.join("bad\u{202e}path");
        fs::create_dir(&invalid).unwrap();
        fs::rename(&cli, invalid.join("naru-cli.exe")).unwrap();
        let invalid_host = invalid.join("naru-cef.exe");
        unavailable(Some(&invalid_host));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn developer_reply_binds_running_family_across_distinct_families_and_members() {
        use naru_browser::profile_family::DeveloperPatch;
        use std::fs;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir()
            .join(format!("naru-cli-families-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let host = root.join("naru-cef.exe");
        let cli = root.join("naru-cli.exe");
        fs::write(&cli, b"fixture").unwrap();

        let fam_a = root.join("Alpha");
        let fam_b = root.join("Beta");
        fs::create_dir(&fam_a).unwrap();
        fs::create_dir(&fam_b).unwrap();

        let created = naru_browser::profile_family::handle_request(
            &fam_a,
            br#"{"action":"create","name":"Work"}"#,
            |_| panic!("unexpected launch"),
        )
        .unwrap();
        let id_a = created["created"].as_str().unwrap();
        let named_a = root.join("Alpha.profiles").join(id_a);
        fs::create_dir_all(&named_a).unwrap();
        Family::of(&fam_a)
            .unwrap()
            .set_developer_setting(DeveloperPatch::DefaultCliProfile(id_a))
            .unwrap();
        Family::of(&fam_a)
            .unwrap()
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(true))
            .unwrap();
        Family::of(&fam_b)
            .unwrap()
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(false))
            .unwrap();

        let body_a = developer_for_host(&named_a, Some(&host)).unwrap();
        assert_eq!(body_a["default_cli_profile"], id_a);
        assert_eq!(body_a["external_mcp_enabled"], true);
        let expected_a = json!({"mcpServers": {"naru": {"command": cli, "args": ["--profile-family", fam_a.to_str().unwrap(), "mcp"]}}});
        assert_eq!(body_a["mcp_configs"]["claude"], format!("{expected_a}\n"));

        let body_b = developer_for_host(&fam_b, Some(&host)).unwrap();
        assert_eq!(body_b["external_mcp_enabled"], false);
        let expected_b = json!({"mcpServers": {"naru": {"command": cli, "args": ["--profile-family", fam_b.to_str().unwrap(), "mcp"]}}});
        assert_eq!(body_b["mcp_configs"]["claude"], format!("{expected_b}\n"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires the local CEF bundle produced by cef-host/bundle.ps1"]
    fn developer_reply_matches_bundled_cli_stdout() {
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("target")
            .join("cef")
            .join("bundle")
            .join("naru-cef");
        let host = bundle.join("naru-cef.exe");
        assert!(host.is_file());
        let bundle_profile = bundle.join("Profile");
        let body = developer_for_host(&bundle_profile, Some(&host)).unwrap();
        let cli = body["cli_path"].as_str().unwrap();
        for client in ["generic", "claude", "codex", "cursor"] {
            let output = std::process::Command::new(cli)
                .args([
                    "--profile-family",
                    bundle_profile.to_str().unwrap(),
                    "mcp",
                    "config",
                    "--client",
                    client,
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{client}: {:?}", output.stderr);
            assert_eq!(
                body["mcp_configs"][client].as_str().unwrap().as_bytes(),
                output.stdout,
                "{client}"
            );
        }
    }

    #[test]
    fn developer_reply_requires_an_existing_resolved_cli_profile() {
        use std::{fs, time::{SystemTime, UNIX_EPOCH}};
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("naru-developer-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let profile = root.join("Profile");
        fs::create_dir(&profile).unwrap();
        let get = || process_profile(&profile, Setting::GetDeveloperSettings {}, json!({}));
        let fields = || {
            let reply = get();
            assert_eq!(reply.status, 200);
            serde_json::from_str::<Json>(&reply.body).unwrap()
        };
        assert_eq!(fields()["default_profile_available"], false);
        let created = naru_browser::profile_family::handle_request(
            &profile, br#"{"action":"create","name":"Work"}"#, |_| panic!("unexpected launch"),
        ).unwrap();
        let id = created["created"].as_str().unwrap();
        let named = root.join("Profile.profiles").join(id);
        Family::of(&named).unwrap().record_browser_activation(SystemTime::now()).unwrap();
        let recent = fields();
        assert_eq!(recent["default_cli_profile"], "last_used");
        assert_eq!(recent["default_profile_available"], true);
        fs::remove_dir(&named).unwrap();
        assert_eq!(fields()["default_profile_available"], false);
        fs::create_dir(&named).unwrap();
        for request in [
            Setting::GetAll {},
            Setting::SetExternalMcpEnabled { value: false },
            Setting::SetDefaultCliProfile { value: id.to_owned() },
        ] {
            let reply = process_profile(&profile, request, json!({}));
            assert_eq!(reply.status, 200);
            let body: Json = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(body["ok"], true);
            for key in ["cli_path", "mcp_configs"] {
                assert_eq!(body.get(key).unwrap(), &recent[key]);
            }
        }
        fs::remove_dir(&profile).unwrap();
        let remaining = fields();
        assert_eq!(remaining["default_profile_available"], true);
        assert_eq!(remaining["external_mcp_enabled"], false);
        let profiles = remaining["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["id"], id);
        fs::remove_dir(&named).unwrap();
        let removed = fields();
        assert_eq!(removed["default_cli_profile"], id);
        assert_eq!(removed["default_profile_available"], false);
        assert_eq!(removed["profiles"], json!([]));
        assert!(!named.exists());
        fs::write(root.join("Profile.profiles/developer-settings.json"), b"{").unwrap();
        assert_eq!(get().status, 409);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settings_and_search_use_disjoint_authenticated_main_documents() {
        let origin = config::shell_origin();
        let base = RequestContext {
            initiator: &origin,
            without_frame: false,
            page: Some(RestrictedPage::Settings),
            browser_id: Some(1),
            document_frame_id: Some("frame"),
            is_off_the_record: false,
        };
        for (path, page, bytes) in [
            (
                SETTINGS_CONTROLS_PATH,
                RestrictedPage::Settings,
                br#"{"op":"get_all"}"#.as_slice(),
            ),
            (
                NEWTAB_SEARCH_PATH,
                RestrictedPage::Newtab,
                br#"{"text":"!g rust"}"#.as_slice(),
            ),
            (
                NEWTAB_NAVIGATE_PATH,
                RestrictedPage::Newtab,
                br#"{"input":"!g rust","disposition":"beside"}"#.as_slice(),
            ),
        ] {
            let ctx = RequestContext {
                page: Some(page),
                ..base
            };
            let call =
                |method, query, context, body| route(method, path, query, context, body, None);
            let ok = || Ok(bytes.to_vec());
            assert!(restricted_route(path));
            assert!(matches!(
                call("POST", "", ctx, ok()),
                Plan::SettingsControl { .. }
            ));
            for denied in [
                RequestContext {
                    initiator: "https://example.com",
                    ..ctx
                },
                RequestContext {
                    browser_id: None,
                    ..ctx
                },
                RequestContext {
                    browser_id: Some(0),
                    ..ctx
                },
                RequestContext {
                    document_frame_id: None,
                    ..ctx
                },
                RequestContext {
                    without_frame: true,
                    ..ctx
                },
                RequestContext {
                    is_off_the_record: true,
                    ..ctx
                },
                RequestContext { page: None, ..ctx },
                RequestContext {
                    page: Some(if page == RestrictedPage::Settings {
                        RestrictedPage::Newtab
                    } else {
                        RestrictedPage::Settings
                    }),
                    ..ctx
                },
                RequestContext {
                    page: Some(RestrictedPage::Vault),
                    ..ctx
                },
            ] {
                assert!(matches!(call("POST","",denied,ok()), Plan::Ready(r) if r.status == 403));
            }
            assert!(matches!(call("POST","q=1",ctx,ok()), Plan::Ready(r) if r.status == 403));
            assert!(matches!(call("GET","",ctx,ok()), Plan::Ready(r) if r.status == 405));
            assert!(
                matches!(call("POST","",ctx,Ok(vec![0;controls::BODY_LIMIT+1])), Plan::Ready(r) if r.status == 413)
            );
        }
        let settings = |body: &str| {
            route("POST", SETTINGS_CONTROLS_PATH, "", base, Ok(body.as_bytes().into()), None)
        };
        assert!(matches!(
            settings(r#"{"op":"set_default_font_size","px":20}"#),
            Plan::SettingsControl { request: Action::Settings(Setting::SetDefaultFontSize { px }), .. }
                if i32::from(px) == 20
        ));
        assert!(matches!(
            settings(r#"{"op":"open_page","target":"history_clear"}"#),
            Plan::SettingsControl {
                request: Action::Settings(Setting::OpenPage { target: controls::OpenPageTarget::HistoryClear }),
                ..
            }
        ));
        for bad in [
            r#"{"op":"clear_browsing_data"}"#,
            r#"{"op":"set_default_zoom","value":125}"#,
            r#"{"op":"set_default_font_size","font_size":20}"#,
            r#"{"op":"open_page","target":"history-visits.html"}"#,
            r#"{"op":"get_all","path":"x"}"#,
            r#"{"op":"set_sidebar_recent_chats","value":4}"#,
            r#"{"op":"set_save_sessions","value":true,"value":false}"#,
            r#"{"op":"set_save_sessions","value":"true"}"#,
        ] {
            assert!(matches!(settings(bad), Plan::Ready(r) if r.status == 400), "{bad}");
        }
        let newtab = RequestContext {
            page: Some(RestrictedPage::Newtab),
            ..base
        };
        for input in ["about:blank 뜻", "chrome://settings 사용법"] {
            let body = json!({"input": input, "disposition": "current"});
            assert!(matches!(
                route(
                    "POST",
                    NEWTAB_NAVIGATE_PATH,
                    "",
                    newtab,
                    Ok(body.to_string().into_bytes()),
                    None,
                ),
                Plan::SettingsControl { request: Action::Navigate(req), .. } if req.input == input
            ));
        }
        for bad in [
            br#"{"input":"rust","disposition":"current","disposition":"beside"}"#.as_slice(),
            br#"{"input":"rust","disposition":"new_window"}"#.as_slice(),
            br#"{"input":"rust","disposition":"current","url":"https://example.test"}"#.as_slice(),
        ] {
            assert!(matches!(
                route("POST", NEWTAB_NAVIGATE_PATH, "", newtab, Ok(bad.to_vec()), None),
                Plan::Ready(reply) if reply.status == 400
            ));
        }
        let history = |fragment: &str| restricted_page(&format!("{origin}/history-visits.html{fragment}"), true);
        assert!(history("#hv-range-delete-title") == Some(RestrictedPage::HistorySources));
        assert!(history("#unknown").is_none());
        for bad in [
            r#"["search"]"#,
            r#"{"text":"a","op":"get_all"}"#,
            r#"{"text":"a","text":"b"}"#,
        ] {
            assert!(
                matches!(route("POST",NEWTAB_SEARCH_PATH,"",RequestContext { page:Some(RestrictedPage::Newtab),..base },
                Ok(bad.as_bytes().into()),None),Plan::Ready(r) if r.status == 400)
            );
        }
        assert!(!base.allows(MINI_POPUP_OPEN_PATH));
        assert!(matches!(
            route(
                "POST",
                MINI_POPUP_OPEN_PATH,
                "",
                RequestContext {
                    without_frame: true,
                    browser_id: None,
                    document_frame_id: None,
                    page: None,
                    ..base
                },
                Ok(b"{}".to_vec()),
                None
            ),
            Plan::OpenMiniPopup
        ));
    }

    #[test]
    fn process_profile_mini_popup_and_controls_keep_lock_order_and_commit_consistency() {
        use std::fs;
        use std::sync::{Arc, Barrier};

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir()
            .join(format!("naru-controls-lock-{}-{stamp}", std::process::id()));
        let profile = root.join("Profile");
        fs::create_dir_all(profile.join("naru")).unwrap();

        let previous_controls = crate::frame::profile_controls();

        let off_reply = process_profile(
            &profile,
            Setting::SetMiniPopupEnabled { value: false },
            json!({}),
        );
        assert_eq!(off_reply.status, 200);
        let off_json: Json = serde_json::from_str(&off_reply.body).unwrap();
        assert_eq!(off_json["mini_popup_enabled"], false);
        assert_eq!(off_json["global_hotkey_registered"], false);
        assert!(!crate::frame::profile_controls().mini_popup_enabled);

        let shot_reply = process_profile(
            &profile,
            Setting::SetScreenshotEnabled { value: false },
            json!({}),
        );
        assert_eq!(shot_reply.status, 200);
        let shot_json: Json = serde_json::from_str(&shot_reply.body).unwrap();
        assert_eq!(shot_json["settings"]["screenshot_enabled"], false);
        assert_eq!(shot_json["settings"]["mini_popup_enabled"], false);
        assert!(!crate::frame::profile_controls().screenshot_enabled);

        // Concurrent SetMiniPopupEnabled + SetScreenshotEnabled + shortcut list must never deadlock
        // and must leave disk settings consistent.
        let barrier = Arc::new(Barrier::new(3));
        let p1 = profile.clone();
        let b1 = Arc::clone(&barrier);
        let t1 = std::thread::spawn(move || {
            b1.wait();
            for i in 0..8 {
                let r = process_profile(
                    &p1,
                    Setting::SetMiniPopupEnabled { value: i % 2 == 0 },
                    json!({}),
                );
                assert_eq!(r.status, 200);
            }
        });
        let p2 = profile.clone();
        let b2 = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            b2.wait();
            for i in 0..8 {
                let r = process_profile(
                    &p2,
                    Setting::SetScreenshotEnabled { value: i % 2 == 1 },
                    json!({}),
                );
                assert_eq!(r.status, 200);
            }
        });
        let p3 = profile.clone();
        barrier.wait();
        for _ in 0..8 {
            let r = super::feature_routes::handle_shortcuts_host_request(&p3, None, true, b"");
            assert_eq!(r.status, 200);
        }
        t1.join().unwrap();
        t2.join().unwrap();

        let disk = controls::read(&profile).unwrap();
        let mem = crate::frame::profile_controls();
        assert_eq!(disk.mini_popup_enabled, mem.mini_popup_enabled);
        assert_eq!(disk.screenshot_enabled, mem.screenshot_enabled);

        crate::frame::set_profile_controls(previous_controls);
        let _ = fs::remove_dir_all(root);
    }
}
