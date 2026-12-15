//! Startup choices for the normal profile. CEF 156 ChromeBrowserContext::ProfileCreated
//! overwrites Chromium's startup mode from persist_session_cookies at every launch.
//! See libcef/browser/chrome/chrome_browser_context.cc at CEF commit 8ea0c73.
//! Retain the user's mode, leaving the actual URL list in Chromium's preference store.
use cef::*;
use std::{cell::RefCell, collections::HashMap, sync::Mutex};

const MODE: &str = "session.restore_on_startup";
const PAGES: &str = "session.startup_urls";
const USER_MODE: &str = "naru.startup_mode";
const UNAVAILABLE: &str = "시작 설정을 읽을 수 없습니다. 화면을 다시 열어 주세요.";
const SAVE_FAILED: &str = "시작 설정을 저장하지 못했습니다. 다시 시도해 주세요.";

pub(super) fn register(registrar: &mut PreferenceRegistrar) {
    if let Some(mut value) = value_create() {
        value.set_int(0);
        registrar.add_preference(Some(&CefString::from(USER_MODE)), Some(&mut value));
    }
}

fn read(context: &RequestContext, pref: &str) -> Option<i32> {
    context
        .preference(Some(&CefString::from(pref)))
        .filter(|value| value.get_type() == ValueType::INT)
        .map(|value| value.int())
}

fn can_set(context: &RequestContext, pref: &str) -> bool {
    context.can_set_preference(Some(&CefString::from(pref))) != 0
}

fn set(context: &RequestContext, pref: &str, value: &mut Value) -> bool {
    let mut error = CefString::from("-");
    context.set_preference(Some(&CefString::from(pref)), Some(value), Some(&mut error)) != 0
}

fn write_mode(context: &RequestContext, pref: &str, mode: i32) -> bool {
    if !can_set(context, pref) {
        return false;
    }
    if read(context, pref) == Some(mode) {
        return true;
    }
    value_create().is_some_and(|mut value| {
        value.set_int(mode) != 0 && set(context, pref, &mut value)
    })
}

fn mirror_mode(context: &RequestContext) {
    if can_set(context, MODE) {
        if let Some(mode @ (1 | 4 | 5)) = read(context, MODE) {
            write_mode(context, USER_MODE, mode);
        }
    }
}

wrap_preference_observer! {
    struct StartupObserver { context: RequestContext }
    impl PreferenceObserver {
        fn on_preference_changed(&self, _name: Option<&CefString>) {
            mirror_mode(&self.context);
        }
    }
}

thread_local! {
    static WATCH: RefCell<Option<Registration>> = const { RefCell::new(None) };
}

pub(super) fn restore_and_watch(context: &RequestContext) {
    if let Some(mode @ (1 | 4 | 5)) = read(context, USER_MODE) {
        write_mode(context, MODE, mode);
    }
    let mut observer = StartupObserver::new(context.clone());
    let registration =
        context.add_preference_observer(Some(&CefString::from(MODE)), Some(&mut observer));
    WATCH.with(|slot| *slot.borrow_mut() = registration);
}

pub(super) fn release() {
    WATCH.with(|slot| slot.borrow_mut().take());
}

pub(super) enum SettingsRequest {
    View,
    FilterPages(Vec<String>),
    SetMode { expected: i32, mode: i32 },
    SetPages { expected: Vec<String>, pages: Vec<String> },
}

impl SettingsRequest {
    pub(super) fn parse(body: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(body).ok()?;
        let int = |key: &str| i32::try_from(value.get(key)?.as_i64()?).ok();
        let pages = |key: &str| {
            value
                .get(key)?
                .as_array()?
                .iter()
                .map(|page| page.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        };
        match value.get("op")?.as_str()? {
            "view" => Some(Self::View),
            "filter_pages" => Some(Self::FilterPages(pages("pages")?)),
            "set_mode" => Some(Self::SetMode {
                expected: int("expected")?,
                mode: int("mode").filter(|&mode| matches!(mode, 1 | 4 | 5))?,
            }),
            "set_pages" => Some(Self::SetPages {
                expected: pages("expected")?,
                pages: pages("pages")?,
            }),
            _ => None,
        }
    }
}

/// Reads and updates the requesting tab's Chromium preferences in one UI task.
pub(super) fn settings(
    context: &RequestContext,
    request: SettingsRequest,
) -> Result<serde_json::Value, String> {
    debug_assert_ne!(currently_on(ThreadId::UI), 0);
    match request {
        SettingsRequest::View => {}
        SettingsRequest::FilterPages(pages) => {
            let urls: Vec<_> = pages.iter().map(|page| startup_url(page)).collect();
            return Ok(serde_json::json!({ "ok": true, "urls": urls }));
        }
        SettingsRequest::SetMode { expected, mode } => {
            if !can_set(context, MODE) {
                return Err("관리 설정으로 시작 방식을 변경할 수 없습니다.".into());
            }
            if read(context, MODE).ok_or(UNAVAILABLE)? != expected {
                return Err("다른 곳에서 시작 방식이 바뀌었습니다. 새로 불러온 뒤 다시 시도해 주세요.".into());
            }
            if !write_mode(context, MODE, mode) {
                return Err(SAVE_FAILED.into());
            }
            // The observer also handles changes made in Chromium's settings.
            // An unchanged MODE value does not notify it.
            mirror_mode(context);
        }
        SettingsRequest::SetPages { expected, pages } => {
            if !can_set(context, PAGES) {
                return Err("관리 설정으로 시작 페이지 목록을 변경할 수 없습니다.".into());
            }
            let (current, all_strings) = read_pages(context).ok_or(UNAVAILABLE)?;
            if !all_strings {
                return Err("시작 페이지 목록에 읽을 수 없는 항목이 있어 저장할 수 없습니다.".into());
            }
            if current != expected {
                return Err("다른 곳에서 시작 페이지 목록이 바뀌었습니다. 새로 불러온 뒤 다시 시도해 주세요.".into());
            }
            let pages = validate_pages(&current, pages)?;
            if pages != current && !write_pages(context, &pages) {
                return Err(SAVE_FAILED.into());
            }
        }
    }
    let mode = read(context, MODE).ok_or(UNAVAILABLE)?;
    let (pages, all_strings) = read_pages(context).ok_or(UNAVAILABLE)?;
    Ok(serde_json::json!({
        "ok": true,
        "mode": mode,
        "pages": pages,
        "can_set_mode": can_set(context, MODE),
        "can_set_pages": all_strings && can_set(context, PAGES),
    }))
}

fn read_pages(context: &RequestContext) -> Option<(Vec<String>, bool)> {
    let value = context.preference(Some(&CefString::from(PAGES)))?;
    let list = value.list()?;
    let pages: Vec<_> = (0..list.size())
        .filter(|&index| list.get_type(index) == ValueType::STRING)
        .map(|index| CefString::from(&list.string(index)).to_string())
        .collect();
    let all_strings = pages.len() == list.size();
    Some((pages, all_strings))
}

fn write_pages(context: &RequestContext, pages: &[String]) -> bool {
    let (Some(mut list), Some(mut value)) = (list_value_create(), value_create()) else {
        return false;
    };
    if !pages.is_empty() && list.set_size(pages.len()) == 0 {
        return false;
    }
    for (index, page) in pages.iter().enumerate() {
        if list.set_string(index, Some(&CefString::from(page.as_str()))) == 0 {
            return false;
        }
    }
    value.set_list(Some(&mut list)) != 0 && set(context, PAGES, &mut value)
}

fn validate_pages(current: &[String], pages: Vec<String>) -> Result<Vec<String>, String> {
    // Each exact occurrence in the old list can be kept. Even an old URL that
    // will not open at startup can be reordered with the rest of the list.
    let mut remaining = HashMap::new();
    for page in current {
        *remaining.entry(page.as_str()).or_insert(0usize) += 1;
    }
    pages
        .into_iter()
        .enumerate()
        .map(|(index, page)| {
            if let Some(count) = remaining.get_mut(page.as_str()).filter(|count| **count > 0) {
                *count -= 1;
                return Ok(page);
            }
            startup_url(&page).ok_or_else(|| format!("{}번째 주소는 시작 페이지로 열 수 없습니다.", index + 1))
        })
        .collect()
}

pub(super) fn has_multiple_startup_pages(context: Option<&RequestContext>) -> bool {
    configured_startup_pages(context).len() > 1
}

pub(super) fn first_url(context: Option<&RequestContext>, shell_ready: bool) -> Option<String> {
    let pages = configured_startup_pages(context);
    if pages.len() > 1 && shell_ready {
        *STARTUP_PAGES.lock().expect("startup pages") = Some((None, pages));
        Some(format!("{}/startup.html", crate::config::shell_origin()))
    } else {
        pages.into_iter().next()
    }
}

pub(super) fn bind(id: i32) {
    if let Some((owner, _)) = STARTUP_PAGES.lock().expect("startup pages").as_mut() {
        *owner = Some(id);
    }
}

// UI thread assigns the first browser ID before the extension page can load.
type StartupPages = (Option<i32>, Vec<String>);
static STARTUP_PAGES: Mutex<Option<StartupPages>> = Mutex::new(None);

fn configured_startup_pages(context: Option<&RequestContext>) -> Vec<String> {
    let global = request_context_get_global_context();
    let Some(context) = context.or(global.as_ref()) else {
        return Vec::new();
    };
    if read(context, MODE) != Some(4) {
        return Vec::new();
    }
    read_pages(context)
        .map(|(pages, _)| pages)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|page| startup_url(&page))
        .collect()
}

fn startup_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let allowed = match url.scheme() {
        "https" | "http" | "file" => true,
        "about" => url.path() == "blank",
        // Browser pages people can use as a home page. Diagnostic commands such as
        // chrome://quit must not execute as browser startup preferences.
        "chrome" => matches!(
            url.host_str(),
            Some(
                "newtab"
                    | "bookmarks"
                    | "history"
                    | "downloads"
                    | "settings"
                    | "extensions"
                    | "apps"
                    | "version"
            )
        ),
        "chrome-extension" => builtin_startup_url(&url),
        _ => false,
    };
    allowed.then(|| url.into())
}

fn builtin_startup_url(url: &url::Url) -> bool {
    if url.host_str() != Some(crate::config::SHELL_EXTENSION_ID)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
    {
        return false;
    }
    // User-facing tabs and named sections. Handoffs stay on their explicit,
    // one-time navigation paths.
    matches!((url.path(), url.fragment()),
        ("/newtab.html" | "/conversation.html" | "/settings.html" | "/tasks.html"
        | "/routines.html" | "/profiles.html" | "/history-visits.html" | "/tab-tidy.html"
        | "/cloud-sync.html" | "/context-activity.html" | "/download-queue.html"
        | "/durable-downloads.html" | "/bookmark-transfer.html" | "/privacy-filter.html"
        | "/password-generator.html" | "/conversation-share.html" | "/usage-report.html"
        | "/remote-tasks.html" | "/device-management.html" | "/vault.html"
        | "/terminal.html" | "/profile-cli.html", None)
        | ("/settings.html", Some(
            "access" | "accounts" | "projects" | "conversations" | "memory" | "skills"
            | "mcp" | "devices" | "general" | "appearance" | "profiles" | "browser-data"
            | "permissions" | "import" | "migration" | "about",
        ))
        | ("/cloud-sync.html", Some(
            "sync-memories" | "sync-changes" | "sync-follows" | "sync-shortcuts"
            | "sync-outbox" | "sync-group",
        ))
        | ("/tab-tidy.html", Some("stg-section"))
    )
}

/// Called only by the built-in startup page, from its own main frame. A
/// different tab cannot consume the pending list. Nothing persists or polls.
pub(super) fn take_pages(browser: Option<i32>) -> Vec<String> {
    let mut pending = STARTUP_PAGES.lock().expect("startup pages");
    if browser.is_some() && pending.as_ref().is_some_and(|(id, _)| *id == browser) {
        return pending.take().unwrap().1;
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_web_pages_and_browsable_internal_pages() {
        assert_eq!(
            startup_url("https://example.test/a?q=1").as_deref(),
            Some("https://example.test/a?q=1")
        );
        assert!(startup_url("chrome://settings/onStartup").is_some());
        assert!(startup_url("file:///D:/example.html").is_some());
        for url in [
            "javascript:void(0)",
            "chrome://quit/",
            "data:text/html,hello",
            "chrome-extension://other/a",
            "relative",
        ] {
            assert!(startup_url(url).is_none());
        }
    }

    #[test]
    fn accepts_builtin_startup_tabs_and_only_their_named_sections() {
        let origin = crate::config::shell_origin();
        for path in [
            "/newtab.html",
            "/conversation.html",
            "/settings.html#general",
            "/tasks.html",
            "/routines.html",
            "/profiles.html",
            "/history-visits.html",
            "/tab-tidy.html#stg-section",
            "/cloud-sync.html#sync-memories",
            "/context-activity.html",
            "/download-queue.html",
            "/durable-downloads.html",
            "/bookmark-transfer.html",
        ] {
            let url = format!("{origin}{path}");
            assert_eq!(startup_url(&url).as_deref(), Some(url.as_str()));
        }
        for path in [
            "/startup.html",
            "/startup-settings.html",
            "/sidepanel.html",
            "/visual-frame.html",
            "/newtab.html#local-search",
            "/conversation.html#naru-session=task",
            "/conversation.html#naru-draft=token",
            "/conversation.html#naru-search-match=1",
            "/conversation-share.html#123456",
            "/durable-downloads.html#prepare-token",
            "/settings.html?beta-welcome=1#accounts",
            "/settings.html?",
            "/settings.html#unknown",
            "/settings.html/extra",
        ] {
            assert!(startup_url(&format!("{origin}{path}")).is_none(), "{path}");
        }
        assert!(startup_url(&format!("{origin}.test/settings.html")).is_none());
        assert!(startup_url(&format!("{origin}:80/settings.html")).is_none());
    }

    #[test]
    fn validates_only_new_occurrences_and_keeps_unedited_urls_in_order() {
        let legacy = "chrome://quit/";
        let old_web = "  https://old.test  ";
        let current = [legacy, old_web, legacy].map(str::to_owned);
        let edited = [old_web, legacy, "https://new.test", legacy].map(str::to_owned);
        let result = validate_pages(&current, edited.to_vec()).unwrap();
        assert_eq!(result, [old_web, legacy, "https://new.test/", legacy]);
        assert!(validate_pages(&current, vec![legacy.to_owned(); 3]).is_err());
        assert!(validate_pages(&current, vec![" chrome://quit/ ".to_owned()]).is_err());
        assert!(validate_pages(&current, Vec::new()).unwrap().is_empty());
    }

    #[test]
    fn requires_a_field_specific_expected_value_for_writes() {
        for mode in [1, 4, 5] {
            let body = format!(r#"{{"op":"set_mode","expected":6,"mode":{mode}}}"#);
            assert!(matches!(
                SettingsRequest::parse(body.as_bytes()),
                Some(SettingsRequest::SetMode { expected: 6, mode: parsed }) if parsed == mode
            ));
        }
        assert!(matches!(SettingsRequest::parse(br#"{"op":"view"}"#), Some(SettingsRequest::View)));
        assert!(matches!(
            SettingsRequest::parse(br#"{"op":"set_pages","expected":["old","old"],"pages":[]}"#),
            Some(SettingsRequest::SetPages { expected, pages }) if expected == ["old", "old"] && pages.is_empty()
        ));
        for body in [
            r#"{"op":"set_mode","mode":4}"#,
            r#"{"op":"set_mode","expected":4,"mode":6}"#,
            r#"{"op":"set_mode","expected":"4","mode":5}"#,
            r#"{"op":"set_pages","pages":[]}"#,
            r#"{"op":"set_pages","expected":[],"pages":[9]}"#,
        ] {
            assert!(SettingsRequest::parse(body.as_bytes()).is_none(), "{body}");
        }
    }

    #[test]
    fn only_the_first_browser_can_take_its_pages_once() {
        let pages = vec![
            "https://one.test/".to_owned(),
            "https://two.test/".to_owned(),
        ];
        *STARTUP_PAGES.lock().unwrap() = Some((None, pages.clone()));
        assert!(take_pages(None).is_empty());
        bind(7);
        assert!(take_pages(Some(8)).is_empty());
        assert_eq!(take_pages(Some(7)), pages);
        assert!(take_pages(Some(7)).is_empty());
    }
}
