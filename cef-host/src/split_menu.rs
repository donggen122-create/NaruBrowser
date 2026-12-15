//! "분할 보기 열기" in the context menu of an ordinary web page.
//!
//! Chromium's own split view is `IDC_NEW_SPLIT_TAB` (cef_command_ids.h). This
//! handler only adds one item to the menu CEF builds and, when the user picks
//! it, runs that native command on the browser host of the page the menu was
//! opened on. The item appears on the background of http(s) pages only: not on
//! editable fields, media, links, selected text, frames or internal pages.
//! Availability is checked again when the item is chosen.
//!
//! Other entries forward the click to Chromium. They include full screen
//! (`IDC_FULLSCREEN`), install and open-in-app (`IDC_INSTALL_PWA`, `IDC_OPEN_IN_PWA_WINDOW`), and
//! "페이지 번역…" (`IDC_SHOW_TRANSLATE`, skipped when CEF's own
//! `IDC_CONTENT_CONTEXT_TRANSLATE` entry is already in the menu). Each is shown
//! only while `can_execute_chrome_command` is true; the install/translate
//! confirmation stays in Chromium. Both web-app commands require HTTPS or loopback HTTP.
//!
//! "페이지에서 찾기…" runs `IDC_FIND`, which opens Chromium's own find bar on the same tab
//! (skipped when the menu already carries a native `IDC_FIND` entry).
//!
//! "PDF로 저장…" follows the same placement rules but is carried out by
//! `page_pdf` (save dialog, then Chromium's `print_to_pdf`); it is shown only
//! while Chromium allows `IDC_PRINT`. "현재 화면을 PNG로 저장…" is carried out by
//! `page_png` (save dialog, then one `Page.captureScreenshot` of the visible page).
//! "오프라인 웹페이지로 저장…" is carried out by `page_archive` (save dialog, then
//! one `Page.captureSnapshot` as MHTML); it is not offered on private pages.
//!
//! "읽기 목록에 추가" and "읽기 목록 열기" forward `IDC_READING_LIST_MENU_ADD_TAB` and
//! `IDC_READING_LIST_MENU_SHOW_UI` the same way. Like the install item, both are
//! hidden and refused for private (off-the-record) browsers.

use cef::*;

/// Inside `MENU_ID_USER_FIRST..=MENU_ID_USER_LAST` (26500..=28500).
const COMMAND_SPLIT_VIEW: i32 = 26510;
const COMMAND_INSTALL_APP: i32 = 26511;
const COMMAND_TRANSLATE: i32 = 26512;
const COMMAND_SAVE_PDF: i32 = 26513;
const COMMAND_FULLSCREEN: i32 = 26514;
const COMMAND_FIND: i32 = 26515;
const COMMAND_SAVE_PNG: i32 = 26516;
const COMMAND_SAVE_MHTML: i32 = 26517;
const COMMAND_READING_ADD: i32 = 26518;
const COMMAND_READING_SHOW: i32 = 26519;
const COMMAND_OPEN_APP: i32 = 26520;
const COMMAND_OPEN_LINK_SPLIT: i32 = 26521;
const COMMAND_OPEN_LINK_PRIVATE: i32 = 26522;
const COMMAND_SELECTION_ASK_AI: i32 = 26523;
const COMMAND_SELECTION_SUMMARIZE: i32 = 26524;
const COMMAND_SELECTION_TRANSLATE: i32 = 26525;
const LABEL: &str = "분할 보기 열기";
const LABEL_INSTALL_APP: &str = "웹 앱 설치…";
const LABEL_TRANSLATE: &str = "페이지 번역…";
const LABEL_READING_ADD: &str = "읽기 목록에 추가";
const LABEL_READING_SHOW: &str = "읽기 목록 열기";
const LABEL_OPEN_LINK_SPLIT: &str = "분할 보기로 링크 열기";
const LABEL_OPEN_LINK_PRIVATE: &str = "비공개 창에서 링크 열기";
const LABEL_SELECTION_ASK_AI: &str = "나루 AI에게 물어보기";
const LABEL_SELECTION_SUMMARIZE: &str = "선택 텍스트 요약 (나루 AI)";
const LABEL_SELECTION_TRANSLATE: &str = "선택 텍스트 번역 (나루 AI)";

pub(crate) fn sanitize_selection_excerpt(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| {
            (!c.is_control() || c == '\n' || c == ' ')
                && !matches!(
                    c,
                    '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{FEFF}'
                        | '\u{061C}'
                        | '\u{180E}'
                )
        })
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn format_selection_prompt(
    kind: &str,
    selection: &str,
    page_url: &str,
) -> Option<(String, String)> {
    let clean_sel = sanitize_selection_excerpt(selection, 4_000);
    if clean_sel.is_empty() {
        return None;
    }
    let clean_url = sanitize_selection_excerpt(page_url, 512);
    let prefix = match kind {
        "summarize" => "다음 선택한 텍스트의 핵심 내용을 한국어로 간결하게 요약해 주세요.",
        "translate" => "다음 선택한 텍스트를 자연스러운 한국어로 번역해 주세요.",
        _ => "다음 선택한 텍스트에 대해 핵심을 설명하고 질문에 답할 준비를 해 주세요.",
    };
    let body = if clean_url.is_empty() {
        format!("{prefix}\n\n\"\"\"\n{clean_sel}\n\"\"\"")
    } else {
        format!("{prefix}\n출처: {clean_url}\n\n\"\"\"\n{clean_sel}\n\"\"\"")
    };
    Some((kind.to_owned(), body))
}

/// Menu entries of this module: (menu command, Chromium command, label).
const ENTRIES: [(i32, i32, &str); 8] = [
    (COMMAND_SPLIT_VIEW, sys::IDC_NEW_SPLIT_TAB, LABEL),
    (COMMAND_INSTALL_APP, sys::IDC_INSTALL_PWA, LABEL_INSTALL_APP),
    (COMMAND_OPEN_APP, sys::IDC_OPEN_IN_PWA_WINDOW, "설치한 웹 앱으로 열기"),
    (COMMAND_TRANSLATE, sys::IDC_SHOW_TRANSLATE, LABEL_TRANSLATE),
    (COMMAND_FULLSCREEN, sys::IDC_FULLSCREEN, "전체 화면 전환"),
    (COMMAND_FIND, sys::IDC_FIND, "페이지에서 찾기…"),
    (COMMAND_READING_ADD, sys::IDC_READING_LIST_MENU_ADD_TAB, LABEL_READING_ADD),
    (COMMAND_READING_SHOW, sys::IDC_READING_LIST_MENU_SHOW_UI, LABEL_READING_SHOW),
];

pub(crate) fn is_web_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// HTTPS, or HTTP on a loopback host (the origins Chromium treats as secure).
fn is_installable_url(url: &str) -> bool {
    use url::{Host, Url};
    let Ok(address) = Url::parse(url) else {
        return false;
    };
    match (address.scheme(), address.host()) {
        ("https", Some(_)) => true,
        ("http", Some(Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(Host::Ipv6(ip))) => ip.is_loopback(),
        ("http", Some(Host::Domain(domain))) => {
            let name = domain.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        _ => false,
    }
}

/// Whether `command` may be offered for `url` at all (before asking Chromium).
fn url_allows(command: i32, url: &str) -> bool {
    match command {
        COMMAND_INSTALL_APP | COMMAND_OPEN_APP => is_installable_url(url),
        _ => is_web_url(url),
    }
}

/// Chromium commands this module never offers in private (off-the-record) browsers.
fn is_private_refused(chrome_command: i32) -> bool {
    matches!(
        chrome_command,
        sys::IDC_INSTALL_PWA
            | sys::IDC_OPEN_IN_PWA_WINDOW
            | sys::IDC_READING_LIST_MENU_ADD_TAB
            | sys::IDC_READING_LIST_MENU_SHOW_UI
    )
}

fn chrome_host(browser: &Browser, chrome_command: i32) -> Option<BrowserHost> {
    if is_private_refused(chrome_command) && crate::tabs::is_off_the_record(browser) {
        return None;
    }
    browser.host().filter(|host| host.can_execute_chrome_command(chrome_command) == 1)
}

/// The page itself was hit: nothing under the pointer but the page.
fn is_plain_page_background(params: &ContextMenuParams) -> bool {
    let flags = sys::cef_context_menu_type_flags_t::from(params.type_flags()).0;
    let others = sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_LINK.0
        | sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_MEDIA.0
        | sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_SELECTION.0
        | sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_EDITABLE.0;
    flags & sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_PAGE.0 != 0
        && flags & others == 0
        && params.media_type() == ContextMenuMediaType::NONE
        && params.is_editable() == 0
        && params.is_custom_menu() == 0
        && params.has_image_contents() == 0
        && CefString::from(&params.link_url()).to_string().is_empty()
        && CefString::from(&params.selection_text()).to_string().is_empty()
        && is_web_url(&CefString::from(&params.page_url()).to_string())
}

wrap_context_menu_handler! {
    pub struct SplitViewMenuHandler;

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            let (Some(browser), Some(params), Some(model)) = (browser, params, model) else {
                return;
            };
            if crate::frame::is_chrome_browser(browser.identifier()) {
                return;
            }
            // Chromium also sets FRAME on top-level pages. Use CEF's frame identity.
            if !frame.is_some_and(|frame| frame.is_main() == 1) {
                return;
            }
            let link_url = CefString::from(&params.link_url()).to_string();
            if !link_url.is_empty() {
                if crate::frame::enabled() && is_web_url(&link_url) {
                    if model.count() > 0 {
                        model.add_separator();
                    }
                    model.add_item(
                        COMMAND_OPEN_LINK_SPLIT,
                        Some(&CefString::from(LABEL_OPEN_LINK_SPLIT)),
                    );
                    model.add_item(
                        COMMAND_OPEN_LINK_PRIVATE,
                        Some(&CefString::from(LABEL_OPEN_LINK_PRIVATE)),
                    );
                }
                return;
            }
            let selection = CefString::from(&params.selection_text()).to_string();
            let page_url = CefString::from(&params.page_url()).to_string();
            if !selection.trim().is_empty()
                && params.is_editable() == 0
                && is_web_url(&page_url)
                && crate::frame::enabled()
                && !crate::tabs::is_off_the_record(browser)
            {
                if model.count() > 0 {
                    model.add_separator();
                }
                model.add_item(
                    COMMAND_SELECTION_ASK_AI,
                    Some(&CefString::from(LABEL_SELECTION_ASK_AI)),
                );
                model.add_item(
                    COMMAND_SELECTION_SUMMARIZE,
                    Some(&CefString::from(LABEL_SELECTION_SUMMARIZE)),
                );
                model.add_item(
                    COMMAND_SELECTION_TRANSLATE,
                    Some(&CefString::from(LABEL_SELECTION_TRANSLATE)),
                );
                return;
            }
            if !is_plain_page_background(params) {
                return;
            }
            let url = CefString::from(&params.page_url()).to_string();
            // CEF's own translate entry already does the job; do not duplicate it.
            let has_native_translate = usize::try_from(model.index_of(sys::IDC_CONTENT_CONTEXT_TRANSLATE))
                .is_ok_and(|index| model.is_visible_at(index) == 1 && model.is_enabled_at(index) == 1);
            let forwarded = ENTRIES.into_iter().filter(|&(command, chrome_command, _)| {
                let native_item = usize::try_from(model.index_of(chrome_command))
                    .is_ok_and(|index| model.is_visible_at(index) == 1 && model.is_enabled_at(index) == 1);
                !native_item && !(command == COMMAND_TRANSLATE && has_native_translate)
                    && url_allows(command, &url)
                    && chrome_host(browser, chrome_command).is_some()
            });
            let is_otr = crate::tabs::is_off_the_record(browser);
            let naru_translate = crate::page_translate_cdp::is_page_translatable_for_menu(&url, is_otr)
                .then_some((
                    crate::page_translate_cdp::COMMAND_NARU_TRANSLATE,
                    0,
                    "나루 페이지 번역 (한국어)",
                ));
            let naru_restore = crate::api::host_page_translate::can_restore(browser).then_some((
                crate::page_translate_cdp::COMMAND_NARU_TRANSLATE_RESTORE,
                0,
                "번역 원문 복원",
            ));
            let save_pdf = crate::page_pdf::available(browser).then_some((COMMAND_SAVE_PDF, 0, crate::page_pdf::LABEL));
            let save_png = (crate::frame::profile_controls().screenshot_enabled && crate::page_png::available(browser)).then_some((COMMAND_SAVE_PNG, 0, crate::page_png::LABEL));
            let save_mhtml =
                crate::page_archive::available(browser).then_some((COMMAND_SAVE_MHTML, 0, crate::page_archive::LABEL));
            let mut separated = false;
            for (command, _, label) in forwarded
                .chain(naru_translate)
                .chain(naru_restore)
                .chain(save_pdf)
                .chain(save_png)
                .chain(save_mhtml)
            {
                // Keep the menu CEF built; entries go last, after one separator.
                if !separated && model.count() > 0 {
                    model.add_separator();
                }
                separated = true;
                model.add_item(command, Some(&CefString::from(label)));
            }
        }

        fn on_context_menu_command(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> ::std::os::raw::c_int {
            if matches!(
                command_id,
                COMMAND_SELECTION_ASK_AI
                    | COMMAND_SELECTION_SUMMARIZE
                    | COMMAND_SELECTION_TRANSLATE
            ) && crate::frame::enabled()
            {
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let (Some(browser), Some(params)) = (browser.filter(|_| is_main), params) {
                    if crate::tabs::is_off_the_record(browser) {
                        return 0;
                    }
                    let selection = CefString::from(&params.selection_text()).to_string();
                    let page_url = CefString::from(&params.page_url()).to_string();
                    if is_web_url(&page_url) {
                        let kind = match command_id {
                            COMMAND_SELECTION_SUMMARIZE => "summarize",
                            COMMAND_SELECTION_TRANSLATE => "translate",
                            _ => "ask",
                        };
                        let title = browser
                            .main_frame()
                            .map(|_| String::new())
                            .unwrap_or_default();
                        return i32::from(crate::frame::queue_selection_prompt_for_browser(
                            browser.identifier(),
                            kind,
                            &selection,
                            &page_url,
                            &title,
                        ));
                    }
                }
                return 0;
            }
            if command_id == COMMAND_OPEN_LINK_SPLIT && crate::frame::enabled() {
                let link_url = params
                    .map(|p| CefString::from(&p.link_url()).to_string())
                    .unwrap_or_default();
                if let Some(browser) = browser {
                    if is_web_url(&link_url) {
                        return i32::from(crate::frame::open_link_in_split_for_browser(
                            browser.identifier(),
                            &link_url,
                        ));
                    }
                }
                return 0;
            }
            if command_id == COMMAND_OPEN_LINK_PRIVATE && crate::frame::enabled() {
                let link_url = params
                    .map(|p| CefString::from(&p.link_url()).to_string())
                    .unwrap_or_default();
                if is_web_url(&link_url) {
                    return i32::from(crate::frame::open_link_in_private_window(&link_url));
                }
                return 0;
            }
            if command_id == COMMAND_SPLIT_VIEW && crate::frame::enabled() {
                if let Some(browser) = browser {
                    return i32::from(crate::frame::toggle_split_for_browser(
                        browser.identifier(),
                    ));
                }
                return 0;
            }
            if command_id == COMMAND_SAVE_PDF {
                // Only for the main frame the menu was built on.
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let Some(browser) = browser.filter(|_| is_main) {
                    crate::page_pdf::start(browser);
                }
                return 1;
            }
            if command_id == COMMAND_SAVE_PNG {
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let Some(browser) = browser.filter(|b| is_main && crate::frame::profile_controls().screenshot_enabled && crate::page_png::available(b)) {
                    crate::page_png::start(browser);
                }
                return 1;
            }
            if command_id == COMMAND_SAVE_MHTML {
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let Some(browser) = browser.filter(|_| is_main) {
                    crate::page_archive::start(browser);
                }
                return 1;
            }
            if command_id == crate::page_translate_cdp::COMMAND_NARU_TRANSLATE {
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let Some(browser) = browser.filter(|_| is_main) {
                    let url = browser
                        .main_frame()
                        .map(|f| CefString::from(&f.url()).to_string())
                        .unwrap_or_default();
                    if crate::page_translate_cdp::is_page_translatable_for_menu(
                        &url,
                        crate::tabs::is_off_the_record(browser),
                    ) {
                        crate::api::host_page_translate::start_from_menu(
                            browser,
                            crate::page_translate_cdp::PageTranslateAction::Translate {
                                target_lang: "ko".to_owned(),
                                tab_id: Some(browser.identifier()),
                            },
                        );
                    }
                }
                return 1;
            }
            if command_id == crate::page_translate_cdp::COMMAND_NARU_TRANSLATE_RESTORE {
                let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
                if let Some(browser) = browser
                    .filter(|_| is_main)
                    .filter(|b| crate::api::host_page_translate::can_restore(b))
                {
                    crate::api::host_page_translate::start_from_menu(
                        browser,
                        crate::page_translate_cdp::PageTranslateAction::Restore {
                            tab_id: Some(browser.identifier()),
                        },
                    );
                }
                return 1;
            }
            let Some((command, chrome_command, _)) =
                ENTRIES.into_iter().find(|(command, _, _)| *command == command_id)
            else {
                return 0;
            };
            let Some(browser) = browser else {
                return 1;
            };
            let url = browser
                .main_frame()
                .map(|frame| CefString::from(&frame.url()).to_string())
                .unwrap_or_default();
            if url_allows(command, &url) {
                if let Some(host) = chrome_host(browser, chrome_command) {
                    host.execute_chrome_command(chrome_command, WindowOpenDisposition::CURRENT_TAB);
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installable_urls_are_https_or_loopback_http() {
        assert!(is_installable_url("https://example.com/app"));
        assert!(is_installable_url("http://localhost:3000/"));
        assert!(is_installable_url("http://fixture.localhost/"));
        assert!(is_installable_url("http://127.0.0.2/"));
        assert!(!is_installable_url("https://"));
        assert!(is_installable_url("http://127.0.0.1/x?y=1"));
        assert!(is_installable_url("http://[::1]:8080/"));
        assert!(!is_installable_url("http://example.com/"));
        assert!(!is_installable_url("http://localhost@evil.example/"));
        assert!(!is_installable_url("http://localhost.evil.example/"));
        assert!(!is_installable_url("file:///c:/a.html"));
    }

    #[test]
    fn translate_and_split_accept_plain_http() {
        assert!(url_allows(COMMAND_TRANSLATE, "http://example.com/"));
        assert!(url_allows(COMMAND_SPLIT_VIEW, "https://example.com/"));
        assert!(!url_allows(COMMAND_INSTALL_APP, "http://example.com/"));
        assert!(!url_allows(COMMAND_OPEN_APP, "http://example.com/"));
        assert!(is_private_refused(sys::IDC_OPEN_IN_PWA_WINDOW));
    }

    #[test]
    fn reading_list_entries_forward_native_commands_and_hide_in_private() {
        assert!(ENTRIES.contains(&(COMMAND_READING_ADD, sys::IDC_READING_LIST_MENU_ADD_TAB, "읽기 목록에 추가")));
        assert!(ENTRIES.contains(&(COMMAND_READING_SHOW, sys::IDC_READING_LIST_MENU_SHOW_UI, "읽기 목록 열기")));
        assert!(is_private_refused(sys::IDC_READING_LIST_MENU_ADD_TAB));
        assert!(is_private_refused(sys::IDC_READING_LIST_MENU_SHOW_UI));
        assert!(!is_private_refused(sys::IDC_NEW_SPLIT_TAB));
    }

    #[test]
    fn selection_prompt_sanitizes_bidi_controls_and_truncates() {
        assert!(format_selection_prompt("ask", "   \u{202E} ", "https://example.com").is_none());
        let long = "가".repeat(5_000);
        let (kind, prompt) = format_selection_prompt(
            "translate",
            &format!("{long}\u{202E}"),
            "https://example.com/article",
        )
        .unwrap();
        assert_eq!(kind, "translate");
        assert!(!prompt.contains('\u{202E}'));
        assert!(prompt.contains("https://example.com/article"));
    }
}
