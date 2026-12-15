//! `webfetch`: reads a page of the public web as Markdown (docs/
//! CEF_R12_TOOLS.md, 2). The address rules are in [`addr`], the requests in
//! [`fetch`], the text encodings in [`charset`] and the conversion of HTML in
//! [`html`].
//!
//! The call is checked for `network` access like the `fetch` of the `repl`
//! tool, once before the first request and once more for every redirect. No
//! cookie is sent, so a page that needs the login of the user is read with
//! `repl`, in a tab. The result is text like every other tool result; the
//! trust boundary around it and the cut of a long one are done by the run.

pub mod addr;
pub mod charset;
pub mod fetch;
pub mod html;

use super::{prefix_at_boundary, Tool, ToolContext, ToolOutput, OPERATION_ABORTED};
use crate::agent_rt::clock::short_id;
use fetch::{Failure, Fetched, Settings};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use url::Url;

pub const WEBFETCH: &str = "webfetch";
/// What is read of a body.
pub const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_TIMEOUT_SECS: u64 = 120;
const MAX_TITLE_BYTES: usize = 300;

pub const COOKIES_NOTE: &str = "Note: the page was read without cookies. For a page that needs \
     the user to be logged in, open it in a tab with `repl`.";
pub const BODY_CUT_NOTE: &str = "[Only the first 5 MiB of the page were read; the rest is cut.]";
pub const TEXT_CUT_NOTE: &str = "[The text was cut at 3 MiB.]";
pub const EMPTY_PAGE: &str = "[The page has no text.]";

/// The error for a kind that is no text, with its media type.
fn not_text(kind: &str) -> String {
    format!("글로 읽을 수 없는 종류입니다({kind})")
}

pub struct WebFetch {
    settings: Settings,
}

/// A debug build whose test says so (`NARU_TEST_WEBFETCH_LOOPBACK=1`) may
/// read from this computer: the live test of the tool has its server there.
/// A release build never does.
#[cfg(debug_assertions)]
fn loopback_for_a_test() -> bool {
    std::env::var("NARU_TEST_WEBFETCH_LOOPBACK").is_ok_and(|value| value.trim() == "1")
}

#[cfg(not(debug_assertions))]
fn loopback_for_a_test() -> bool {
    false
}

impl WebFetch {
    pub fn new() -> Self {
        Self {
            settings: Settings {
                allow_loopback: loopback_for_a_test(),
                resolver: fetch::system_resolver(),
            },
        }
    }

    /// For a test that reads from a server of its own: a loopback address
    /// is allowed and, when `resolver` is given, names are looked up in it.
    #[cfg(test)]
    pub(crate) fn for_test(resolver: Option<fetch::Resolver>) -> Self {
        Self {
            settings: Settings {
                allow_loopback: true,
                resolver: resolver.unwrap_or_else(fetch::system_resolver),
            },
        }
    }
}

impl Default for WebFetch {
    fn default() -> Self {
        Self::new()
    }
}

/// How a page is read, by its media type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Html,
    Text,
}

/// The media type of a `Content-Type` value, in lower case.
fn media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn classify(media: &str) -> Option<Kind> {
    match media {
        "text/html" | "application/xhtml+xml" => Some(Kind::Html),
        "application/json" | "application/xml" => Some(Kind::Text),
        _ if media.starts_with("text/") => Some(Kind::Text),
        _ if media.ends_with("+json") || media.ends_with("+xml") => Some(Kind::Text),
        _ => None,
    }
}

/// A body that came without a media type: markup if it looks like markup,
/// text if it has no binary byte.
fn sniff(body: &[u8]) -> Option<Kind> {
    let head = &body[..body.len().min(1_024)];
    if head.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(head)
        .trim_start()
        .to_ascii_lowercase();
    if text.starts_with("<!doctype html") || text.starts_with("<html") {
        Some(Kind::Html)
    } else {
        Some(Kind::Text)
    }
}

/// What a page becomes.
struct Read {
    title: Option<String>,
    text: String,
    /// The conversion was cut.
    cut: bool,
}

fn read_page(page: &Fetched, kind: Kind, include_images: bool) -> Read {
    let header_charset = page
        .content_type
        .as_deref()
        .and_then(charset::charset_of_content_type);
    let (decoded, _) = charset::decode(&page.body, header_charset.as_deref(), kind == Kind::Html);
    match kind {
        Kind::Html => {
            let converted = html::to_markdown(&decoded, &page.final_url, include_images);
            Read {
                title: converted.title,
                text: converted.markdown,
                cut: converted.cut,
            }
        }
        Kind::Text => Read {
            title: None,
            text: decoded.replace("\r\n", "\n").trim().to_owned(),
            cut: false,
        },
    }
}

fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

impl Tool for WebFetch {
    fn name(&self) -> &str {
        WEBFETCH
    }

    fn description(&self) -> &str {
        "Read a web page or a text document from the public internet and return it as Markdown. \
         Give an http or https address. An HTML page is converted (title, headings, links with \
         absolute addresses, lists, tables, code); plain text, JSON and XML come back as they \
         are; images, PDFs and other files are not read. Only the public web is read: not this \
         computer, not a local or private network, and no page that needs the user to be \
         logged in, because no cookies are sent. For such a page open a tab with `repl`. \
         Redirects are followed up to 5 times, and at most 5 MiB of a page are read."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string", "minLength": 1, "maxLength": addr::MAX_URL_CHARS,
                    "description": "The http or https address to read."
                },
                "timeout": {
                    "type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_SECS,
                    "description": "Seconds the whole fetch may take; 30 when left out."
                },
                "include_images": {
                    "type": "boolean",
                    "description": "Keep images as ![alt](address) in the Markdown. Images are \
                                    left out unless this is true."
                },
                "useCookies": {
                    "type": "boolean",
                    "description": "Has no effect: no browser cookies are ever sent. For a page \
                                    that needs a login, open it in a tab with `repl`."
                }
            },
            "required": ["url"],
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        let url = arguments["url"].as_str()?.trim();
        (!url.is_empty()).then(|| prefix_at_boundary(url, 200).to_owned())
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let raw = arguments["url"].as_str().unwrap_or_default().trim();
        if raw.is_empty() {
            return Err("url must be an http or https address.".into());
        }
        if raw.chars().count() > addr::MAX_URL_CHARS {
            return Err(addr::URL_TOO_LONG.into());
        }
        let timeout = match arguments.get("timeout") {
            None | Some(Value::Null) => DEFAULT_TIMEOUT_SECS,
            Some(value) => match value.as_u64() {
                Some(seconds) if (1..=MAX_TIMEOUT_SECS).contains(&seconds) => seconds,
                _ => {
                    return Err(format!(
                        "timeout must be a whole number of seconds from 1 to {MAX_TIMEOUT_SECS}."
                    ))
                }
            },
        };
        let include_images = arguments["include_images"].as_bool().unwrap_or(false);
        let use_cookies = arguments["useCookies"].as_bool().unwrap_or(false);
        let url = Url::parse(raw).map_err(|_| addr::NOT_A_URL.to_owned())?;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout);

        let failed = |failure: Failure| -> Result<ToolOutput, String> {
            match failure {
                Failure::Aborted => Err(OPERATION_ABORTED.into()),
                Failure::TimedOut => Err(format!(
                    "The page did not finish loading within {timeout} seconds."
                )),
                Failure::Text(text) => Err(text),
                Failure::Status { status, final_url } => Ok(ToolOutput::error(format!(
                    "The server answered with HTTP status {status}."
                ))
                .with_details(json!({
                    "url": raw, "finalUrl": final_url, "status": status
                }))),
            }
        };

        let page = match fetch::fetch(&self.settings, url, deadline, context.gate, context.cancel) {
            Ok(page) => page,
            Err(failure) => return failed(failure),
        };
        let media = page
            .content_type
            .as_deref()
            .map(media_type)
            .filter(|media| !media.is_empty());
        let kind = match &media {
            Some(media) => classify(media).ok_or_else(|| not_text(media))?,
            None => sniff(&page.body).ok_or_else(|| not_text("unknown"))?,
        };
        // The conversion is work of its own and has the rest of the time.
        let page = std::sync::Arc::new(page);
        let converting = std::sync::Arc::clone(&page);
        let deadline = deadline.max(Instant::now() + Duration::from_secs(1));
        let read = match fetch::off_thread(context.cancel, deadline, move || {
            read_page(&converting, kind, include_images)
        }) {
            Ok(read) => read,
            Err(failure) => return failed(failure),
        };

        let final_url = page.final_url.to_string();
        let title = read
            .title
            .as_deref()
            .map(|title| prefix_at_boundary(title, MAX_TITLE_BYTES).to_owned());
        let mut text = String::new();
        if use_cookies {
            text.push_str(COOKIES_NOTE);
            text.push_str("\n\n");
        }
        if let Some(title) = &title {
            text.push_str("# ");
            text.push_str(title);
            text.push('\n');
        }
        // The id is what a `<citation refs="...">` of the answer names (the
        // prompt asks for citations when this tool is there).
        let source_id = format!("web{}", short_id(context.ids));
        text.push_str("Source: ");
        text.push_str(&final_url);
        text.push_str("\nSource id: ");
        text.push_str(&source_id);
        text.push_str("\n\n");
        if read.text.is_empty() {
            text.push_str(EMPTY_PAGE);
        } else {
            text.push_str(&read.text);
        }
        if read.cut {
            text.push_str("\n\n");
            text.push_str(TEXT_CUT_NOTE);
        }
        if page.truncated {
            text.push_str("\n\n");
            text.push_str(BODY_CUT_NOTE);
        }
        let source_title = title.clone().unwrap_or_else(|| host_of(&page.final_url));
        Ok(ToolOutput::text(text).with_details(json!({
            "url": raw,
            "finalUrl": final_url,
            "status": page.status,
            "title": title,
            "contentType": media,
            "bytes": page.body.len(),
            "truncated": page.truncated || read.cut,
            "sources": [{
                "id": source_id,
                "url": final_url,
                "title": source_title
            }]
        })))
    }
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
