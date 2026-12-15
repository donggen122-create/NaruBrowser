//! `POST /v1/default-apps`: opens the Windows "Default apps" settings page for
//! the app registered by the MSI as `RegisteredApplications\NaruBrowser`.
//!
//! One fixed action. The body must be exactly `{"action":"open"}`; the URI is a
//! constant, handed to `ShellExecuteW` with the `open` verb. No page-supplied
//! text, shell command line, program path or registry value is involved, and
//! the default association is never changed here: the user picks it in the
//! Settings window.

use serde_json::{json, Value};

/// Must equal the MSI's `RegisteredAppName` (`NaruMsi.ps1`).
pub const DEFAULT_APPS_URI: &str = "ms-settings:defaultapps?registeredAppUser=NaruBrowser";
/// Longest accepted request body.
pub const MAX_REQUEST_BYTES: usize = 256;

#[cfg(not(windows))]
const UNSUPPORTED: &str = "이 운영체제에서는 기본 앱 설정 화면을 열 수 없습니다.";
const NOT_OPENED: &str = "Windows 기본 앱 설정 화면을 열지 못했습니다. Windows 설정에서 직접 열어 주세요.";
const BAD_REQUEST: &str = "기본 앱 요청이 올바르지 않습니다.";

/// True only for the object `{"action":"open"}` and nothing else.
fn is_open_request(body: &[u8]) -> bool {
    matches!(
        serde_json::from_slice::<Value>(body),
        Ok(Value::Object(map)) if map.len() == 1 && map.get("action").and_then(Value::as_str) == Some("open")
    )
}

/// Validates `body` and calls `launch` with the fixed URI.
pub fn handle_request(
    body: &[u8],
    launch: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Value, String> {
    if !is_open_request(body) {
        return Err(BAD_REQUEST.into());
    }
    launch(DEFAULT_APPS_URI)?;
    Ok(json!({ "ok": true, "action": "open" }))
}

/// The real launch: the default handler of `ms-settings:`, visible to the user.
pub fn open_settings(owner: isize, uri: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                window: *mut c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show: i32,
            ) -> *mut c_void;
        }
        const SW_SHOWNORMAL: i32 = 1;
        let wide = |text: &str| -> Vec<u16> {
            std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
        };
        let (verb, target) = (wide("open"), wide(uri));
        // SAFETY: both strings are NUL-terminated and outlive the call; the
        // other pointers are null.
        let result = unsafe {
            ShellExecuteW(
                owner as *mut c_void,
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success.
        if result as usize > 32 {
            Ok(())
        } else {
            Err(NOT_OPENED.into())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, uri, NOT_OPENED);
        Err(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_is_the_fixed_registered_app_settings_page() {
        assert_eq!(DEFAULT_APPS_URI, "ms-settings:defaultapps?registeredAppUser=NaruBrowser");
    }

    #[test]
    fn only_the_exact_open_body_launches_the_fixed_uri() {
        for body in [
            r#"{"action":"open"}"#,
            r#" { "action" : "open" } "#,
        ] {
            let mut seen = None;
            let answer = handle_request(body.as_bytes(), |uri| {
                seen = Some(uri.to_owned());
                Ok(())
            })
            .unwrap();
            assert_eq!(seen.as_deref(), Some(DEFAULT_APPS_URI));
            assert_eq!(answer["ok"], true);
        }
    }

    #[test]
    fn every_other_body_is_refused_without_launching() {
        for body in [
            "",
            "{}",
            "[]",
            "null",
            r#"{"action":"Open"}"#,
            r#"{"action":"close"}"#,
            r#"{"action":"open","uri":"ms-settings:network"}"#,
            r#"{"action":"open","action":"open","x":1}"#,
            r#"{"action":["open"]}"#,
            r#"{"uri":"calc.exe"}"#,
            r#"{"action":"open"} trailing"#,
        ] {
            let result = handle_request(body.as_bytes(), |_| panic!("launched for {body:?}"));
            assert!(result.is_err(), "{body:?}");
        }
    }

    #[test]
    fn launch_failure_is_reported_as_an_error() {
        let result = handle_request(br#"{"action":"open"}"#, |_| Err(NOT_OPENED.into()));
        assert_eq!(result.unwrap_err(), NOT_OPENED);
    }
}
