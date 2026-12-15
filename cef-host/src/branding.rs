//! Product naming without a patched Chromium build.
//!
//! * User agent: Chromium's reduced UA plus a trailing `Naru/<version>` token
//!   (the same shape Edge and Opera use), so sites that look for `Chrome/` keep
//!   working.
//! * UI strings: `CefResourceBundleHandler::GetLocalizedString` sees every
//!   localized string request. The handler fetches the stock string and replaces
//!   the product word "Chromium" with "나루". This covers the window title
//!   ("<page> - 나루"), menus and settings text. It does not cover text that is
//!   not a localized string: the exe's version resource (Task Manager name),
//!   images, and `navigator.userAgentData.brands`.

use cef::*;
use std::cell::Cell;

pub const PRODUCT_NAME: &str = "나루";
pub const UA_PRODUCT_TOKEN: &str = "Naru/1.3";

pub fn user_agent() -> String {
    format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/{}.0.0.0 Safari/537.36 {UA_PRODUCT_TOKEN}",
        sys::CHROME_VERSION_MAJOR
    )
}

/// Replaces the product word "Chromium". Left alone: "Chromium OS"/"ChromiumOS",
/// and occurrences inside a longer token such as a host name (chromium.org is
/// lower-case anyway) or an identifier.
pub fn rebrand(text: &str) -> Option<String> {
    const WORD: &str = "Chromium";
    if !text.contains(WORD) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(index) = rest.find(WORD) {
        let before = rest[..index].chars().next_back();
        let after = &rest[index + WORD.len()..];
        let glued_before = before.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '_' | '-'));
        let glued_after = after.starts_with("OS")
            || after.starts_with(" OS")
            || after.starts_with('.')
                && after[1..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            || after.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        out.push_str(&rest[..index]);
        if glued_before || glued_after {
            out.push_str(WORD);
        } else {
            out.push_str(PRODUCT_NAME);
            changed = true;
        }
        rest = after;
    }
    out.push_str(rest);
    changed.then_some(out)
}

thread_local! {
    static IN_LOOKUP: Cell<bool> = const { Cell::new(false) };
}

wrap_resource_bundle_handler! {
    pub struct NaruResourceBundleHandler;

    impl ResourceBundleHandler {
        fn localized_string(&self, string_id: i32, string: Option<&mut CefString>) -> i32 {
            // The nested lookup below comes back here: answer "use the default".
            if IN_LOOKUP.with(|flag| flag.replace(true)) {
                return 0;
            }
            let stock = resource_bundle_get_global()
                .map(|bundle| CefString::from(&bundle.localized_string(string_id)).to_string());
            IN_LOOKUP.with(|flag| flag.set(false));

            let (Some(stock), Some(string)) = (stock, string) else {
                return 0;
            };
            match rebrand(&stock) {
                Some(text) if string.try_set(&text) => 1,
                _ => 0,
            }
        }
    }
}
