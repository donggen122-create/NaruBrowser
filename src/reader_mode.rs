//! Zero-crate, zero-regex, O(n) bounded HTML reader extractor (`src/reader_mode.rs`).
//!
//! Security & stability guarantees (P7-3 Amendment 6 & Scope Trim #1):
//! - Allows ONLY validated `http://` and `https://` source URLs.
//! - Truncates oversized input (`> 1 MiB`) strictly on UTF-8 char boundaries (`is_char_boundary`).
//! - Implements non-nesting RawText mode for `script`, `style`, `textarea`, `title`, `xmp`.
//! - Never pushes HTML5 void elements onto the DOM stack and implicitly closes `<p>`/`<li>`.
//! - On `MAX_TOKEN_BYTES` overflow, stops buffering while continuing to consume until closing
//!   delimiters (`>`, `-->`, `</tag>`) so trailing CSS/script text never leaks into output.
//! - Decodes HTML entities in a single left-to-right pass with capped numeric digit counts.
//! - Filters ad/noise containers by exact ASCII token matching (never bare `"ad"` substring).
//! - Keeps inline `<a href>` text inline without generating `LinkCard` blocks.

use serde::Serialize;
use url::Url;

pub const MAX_READER_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_TOKEN_BYTES: usize = 16 * 1024;
pub const MAX_DOM_DEPTH: usize = 64;
pub const MAX_OUTPUT_BLOCKS: usize = 400;
pub const MAX_BLOCK_CHARS: usize = 4096;
pub const MAX_TITLE_CHARS: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReaderBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Quote { text: String },
    List { ordered: bool, items: Vec<String> },
    Code { text: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReaderDocument {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    pub source_url: String,
    pub reading_time_mins: u32,
    pub word_count: usize,
    pub blocks: Vec<ReaderBlock>,
    pub truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawTextTag {
    Script,
    Style,
    Textarea,
    Title,
    Xmp,
}

impl RawTextTag {
    fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Style => "style",
            Self::Textarea => "textarea",
            Self::Title => "title",
            Self::Xmp => "xmp",
        }
    }

    fn from_name(lower: &str) -> Option<Self> {
        match lower {
            "script" => Some(Self::Script),
            "style" => Some(Self::Style),
            "textarea" => Some(Self::Textarea),
            "title" => Some(Self::Title),
            "xmp" => Some(Self::Xmp),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct StackFrame {
    tag: String,
    in_article: bool,
    skip_depth: bool,
    in_quote: bool,
    in_pre: bool,
    list_kind: Option<bool>,
}

/// Allows only clean `http://` or `https://` URLs with a non-empty host.
pub fn is_reader_eligible_url(raw: &str) -> bool {
    if raw.len() > 4096
        || raw
            .chars()
            .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c))
    {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && !host.is_empty()
        && !host.eq_ignore_ascii_case("naru-api.localhost")
        && !host.eq_ignore_ascii_case("naru.localhost")
}

fn truncate_utf8_safe(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn sanitize_clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| (!c.is_control() || matches!(c, '\n' | '\t')) && !crate::channels::is_bidi_or_format_char(*c))
        .collect()
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_BLOCK_CHARS));
    let mut out_chars = 0usize;
    let mut prev_space = true;
    for ch in s.chars() {
        if crate::channels::is_bidi_or_format_char(ch)
            || (ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                out_chars += 1;
                prev_space = true;
            }
        } else {
            out.push(ch);
            out_chars += 1;
            prev_space = false;
        }
        if out_chars >= MAX_BLOCK_CHARS {
            break;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn decode_entities_single_pass(input: &str) -> String {
    if !input.contains('&') {
        return sanitize_clean_text(input);
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_semi) = bytes[i + 1..].iter().take(16).position(|&b| b == b';') {
                let entity = &input[i + 1..i + 1 + rel_semi];
                if let Some(decoded) = decode_single_entity(entity) {
                    if (!decoded.is_control() || matches!(decoded, '\n' | '\t'))
                        && !crate::channels::is_bidi_or_format_char(decoded)
                    {
                        out.push(decoded);
                    }
                    i += rel_semi + 2;
                    continue;
                }
            }
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        if ch == '\0' {
            i += 1;
            continue;
        }
        if (!ch.is_control() || matches!(ch, '\n' | '\t')) && !crate::channels::is_bidi_or_format_char(ch) {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let code = u32::from_str_radix(hex, 16).ok()?;
        return safe_codepoint(code);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        if dec.is_empty() || dec.len() > 7 || !dec.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let code = dec.parse::<u32>().ok()?;
        return safe_codepoint(code);
    }
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" | "#39" => Some('\''),
        "nbsp" => Some(' '),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        _ => None,
    }
}

fn safe_codepoint(code: u32) -> Option<char> {
    if code == 0 || (0xD800..=0xDFFF).contains(&code) || code > 0x10_FFFF {
        return None;
    }
    char::from_u32(code)
}

fn is_void_element(lower_tag: &str) -> bool {
    matches!(
        lower_tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_noise_tag(lower_tag: &str) -> bool {
    matches!(
        lower_tag,
        "nav"
            | "footer"
            | "aside"
            | "form"
            | "dialog"
            | "noscript"
            | "svg"
            | "canvas"
            | "iframe"
            | "template"
            | "button"
            | "select"
    )
}

fn is_block_tag(lower_tag: &str) -> bool {
    matches!(
        lower_tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "ul"
    )
}

fn is_noise_token(token: &str) -> bool {
    if matches!(
        token,
        "ad" | "ads"
            | "advert"
            | "advertisement"
            | "advertising"
            | "adsense"
            | "adbox"
            | "sponsored"
            | "promo"
            | "cookie"
            | "cookies"
            | "newsletter"
            | "subscribe"
            | "sidebar"
            | "breadcrumb"
            | "breadcrumbs"
            | "comments"
            | "comment"
            | "popup"
            | "modal"
            | "social"
            | "share"
            | "footer"
            | "navbar"
            | "gnb"
            | "lnb"
    ) {
        return true;
    }
    matches!(
        token,
        "ad-slot"
            | "ad-container"
            | "ad-banner"
            | "ad-wrap"
            | "ad-box"
            | "ad-unit"
            | "cookie-banner"
            | "cookie-consent"
            | "social-share"
            | "comment-list"
            | "promo-banner"
    )
}

fn has_noise_marker(attr_val: &str) -> bool {
    for raw_tok in attr_val.split_whitespace() {
        let lower = raw_tok.to_ascii_lowercase();
        if is_noise_token(&lower) {
            return true;
        }
        // Check delimited segments without triggering on words like "reading", "header", "shadow", "padding".
        for sub in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
            if !sub.is_empty() && sub != "ad" && is_noise_token(sub) {
                return true;
            }
            if sub == "ad"
                && (lower.starts_with("ad-")
                    || lower.ends_with("-ad")
                    || lower.contains("-ad-")
                    || lower.starts_with("ad_")
                    || lower.ends_with("_ad"))
            {
                return true;
            }
        }
    }
    false
}

fn find_raw_end_tag(haystack: &str, start: usize, tag_name: &str) -> Option<(usize, usize)> {
    let bytes = haystack.as_bytes();
    let needle = tag_name.as_bytes();
    let mut i = start;
    while i + 2 + needle.len() < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let candidate_end = i + 2 + needle.len();
            if bytes[i + 2..candidate_end].eq_ignore_ascii_case(needle) {
                let next_b = bytes[candidate_end];
                if next_b == b'>' || next_b == b'/' || next_b.is_ascii_whitespace() {
                    let mut close_pos = candidate_end;
                    while close_pos < bytes.len() && bytes[close_pos] != b'>' {
                        close_pos += 1;
                    }
                    let after_gt = if close_pos < bytes.len() {
                        close_pos + 1
                    } else {
                        bytes.len()
                    };
                    return Some((i, after_gt));
                }
            }
        }
        i += 1;
    }
    None
}

fn find_comment_end(haystack: &str, start: usize) -> Option<usize> {
    haystack[start..].find("-->").map(|off| start + off + 3)
}

fn parse_tag_slice(tag_inner: &str) -> (bool, bool, String, Vec<(String, String)>) {
    let trimmed = tag_inner.trim();
    let is_close = trimmed.starts_with('/');
    let rest = if is_close {
        trimmed[1..].trim_start()
    } else {
        trimmed
    };
    let is_self_closing = !is_close && trimmed.ends_with('/');
    let body = if is_self_closing && !rest.is_empty() {
        rest[..rest.len() - 1].trim_end()
    } else {
        rest
    };

    let mut name_end = 0;
    for (idx, ch) in body.char_indices() {
        if ch.is_ascii_whitespace() || ch == '/' {
            break;
        }
        name_end = idx + ch.len_utf8();
    }
    let tag_name = body[..name_end].to_ascii_lowercase();
    let mut attrs = Vec::new();
    if is_close || name_end >= body.len() {
        return (is_close, is_self_closing, tag_name, attrs);
    }

    let attr_src = &body[name_end..];
    let bytes = attr_src.as_bytes();
    let mut i = 0;
    while i < bytes.len() && attrs.len() < 32 {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let key = attr_src[key_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                val = attr_src[val_start..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = attr_src[val_start..i].to_string();
            }
        }
        if !key.is_empty() {
            attrs.push((key, decode_entities_single_pass(&val)));
        }
    }
    (is_close, is_self_closing, tag_name, attrs)
}

fn find_tag_close(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

enum CaptureKind {
    Heading(u8),
    Paragraph,
    Quote,
    ListItem,
    Code,
}

/// Extracts clean, distraction-free reader blocks from raw HTML on a valid HTTP(S) page.
pub fn extract_reader_document(raw_html: &str, source_url: &str) -> Result<ReaderDocument, String> {
    if !is_reader_eligible_url(source_url) {
        return Err("리더 모드는 http:// 또는 https:// 웹 페이지에서만 사용할 수 있습니다.".into());
    }
    let clean_url = source_url.trim().to_string();
    let (html, mut truncated) = truncate_utf8_safe(raw_html, MAX_READER_INPUT_BYTES);

    let mut stack: Vec<StackFrame> = Vec::with_capacity(32);
    let mut meta_title: Option<String> = None;
    let mut raw_title: Option<String> = None;
    let mut meta_byline: Option<String> = None;
    let mut meta_site: Option<String> = None;

    let mut all_blocks: Vec<(bool, ReaderBlock)> = Vec::new();
    let mut current_capture: Option<(CaptureKind, bool, String)> = None;
    let mut pending_list: Option<(bool, bool, Vec<String>)> = None;

    let flush_current = |cap: &mut Option<(CaptureKind, bool, String)>,
                         plist: &mut Option<(bool, bool, Vec<String>)>,
                         blocks: &mut Vec<(bool, ReaderBlock)>,
                         trunc: &mut bool| {
        let Some((kind, in_article, raw_text)) = cap.take() else {
            return;
        };
        let cleaned = match kind {
            CaptureKind::Code => {
                let s = sanitize_clean_text(&raw_text);
                s.trim_matches('\n').chars().take(MAX_BLOCK_CHARS).collect::<String>()
            }
            _ => collapse_whitespace(&raw_text),
        };
        if cleaned.is_empty() {
            return;
        }
        match kind {
            CaptureKind::ListItem => {
                if let Some((_, _, items)) = plist.as_mut() {
                    if items.len() < 128 {
                        items.push(cleaned);
                    } else {
                        *trunc = true;
                    }
                } else if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::Paragraph { text: cleaned }));
                } else {
                    *trunc = true;
                }
            }
            CaptureKind::Heading(level) => {
                if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::Heading { level, text: cleaned }));
                } else {
                    *trunc = true;
                }
            }
            CaptureKind::Quote => {
                if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::Quote { text: cleaned }));
                } else {
                    *trunc = true;
                }
            }
            CaptureKind::Code => {
                if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::Code { text: cleaned }));
                } else {
                    *trunc = true;
                }
            }
            CaptureKind::Paragraph => {
                if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::Paragraph { text: cleaned }));
                } else {
                    *trunc = true;
                }
            }
        }
    };

    let flush_list = |plist: &mut Option<(bool, bool, Vec<String>)>,
                      blocks: &mut Vec<(bool, ReaderBlock)>,
                      trunc: &mut bool| {
        if let Some((ordered, in_article, items)) = plist.take() {
            if !items.is_empty() {
                if blocks.len() < MAX_OUTPUT_BLOCKS {
                    blocks.push((in_article, ReaderBlock::List { ordered, items }));
                } else {
                    *trunc = true;
                }
            }
        }
    };

    let is_skipping = |stk: &[StackFrame]| stk.last().is_some_and(|f| f.skip_depth);
    let in_article_now = |stk: &[StackFrame]| stk.last().is_some_and(|f| f.in_article);

    let bytes = html.as_bytes();
    let mut pos = 0usize;
    let mut capture_chars = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            // Comments
            if html[pos..].starts_with("<!--") {
                match find_comment_end(html, pos + 4) {
                    Some(end_pos) => {
                        if end_pos - pos > MAX_TOKEN_BYTES {
                            truncated = true;
                        }
                        pos = end_pos;
                    }
                    None => {
                        // Unterminated comment: consume remaining input cleanly without leaking raw text.
                        truncated = true;
                        break;
                    }
                }
                continue;
            }
            // Literal `<` in text (`<` not followed by tag-name starter `/`, `!`, `?`, ASCII alpha)
            let Some(&next_b) = bytes.get(pos + 1) else {
                if !is_skipping(&stack) {
                    if let Some((_, _, ref mut buf)) = current_capture {
                        if capture_chars < MAX_BLOCK_CHARS {
                            buf.push('<');
                            capture_chars += 1;
                        } else {
                            truncated = true;
                        }
                    }
                }
                pos += 1;
                continue;
            };
            if !(next_b.is_ascii_alphabetic() || matches!(next_b, b'/' | b'!' | b'?')) {
                if !is_skipping(&stack) {
                    if let Some((_, _, ref mut buf)) = current_capture {
                        if capture_chars < MAX_BLOCK_CHARS {
                            buf.push('<');
                            capture_chars += 1;
                        } else {
                            truncated = true;
                        }
                    }
                }
                pos += 1;
                continue;
            }
            // Doctype / PI / Declaration
            if next_b == b'!' || next_b == b'?' {
                match find_tag_close(html, pos + 2) {
                    Some(gt_idx) => {
                        if gt_idx + 1 - pos > MAX_TOKEN_BYTES {
                            truncated = true;
                        }
                        pos = gt_idx + 1;
                    }
                    None => {
                        truncated = true;
                        break;
                    }
                }
                continue;
            }

            let Some(gt_idx) = find_tag_close(html, pos + 1) else {
                truncated = true;
                break;
            };
            let tag_total = gt_idx + 1 - pos;
            if tag_total > MAX_TOKEN_BYTES {
                truncated = true;
                let mut head_end = (pos + 1 + 64).min(gt_idx);
                while head_end > pos + 1 && !html.is_char_boundary(head_end) {
                    head_end -= 1;
                }
                let (is_close_ovr, _, name_ovr, _) = parse_tag_slice(&html[pos + 1..head_end]);
                pos = gt_idx + 1;
                if !is_close_ovr {
                    if let Some(raw_tag) = RawTextTag::from_name(&name_ovr) {
                        pos = match find_raw_end_tag(html, pos, raw_tag.as_str()) {
                            Some((_, ae)) => ae,
                            None => bytes.len(),
                        };
                    }
                }
                continue;
            }
            let inner = &html[pos + 1..gt_idx];
            pos = gt_idx + 1;
            let (is_close, is_self_closing, tag_name, attrs) = parse_tag_slice(inner);
            if tag_name.is_empty() {
                continue;
            }

            // Non-nesting RawText elements (`script`, `style`, `textarea`, `title`, `xmp`)
            if !is_close {
                if let Some(raw_tag) = RawTextTag::from_name(&tag_name) {
                    let (content_end, after_end) =
                        match find_raw_end_tag(html, pos, raw_tag.as_str()) {
                            Some((ce, ae)) => (ce, ae),
                            None => {
                                truncated = true;
                                (bytes.len(), bytes.len())
                            }
                        };
                    if raw_tag == RawTextTag::Title && raw_title.is_none() && !is_skipping(&stack) {
                        let (bounded, was_tr) =
                            truncate_utf8_safe(&html[pos..content_end], MAX_TOKEN_BYTES);
                        if was_tr {
                            truncated = true;
                        }
                        let decoded = collapse_whitespace(&decode_entities_single_pass(bounded));
                        if !decoded.is_empty() {
                            raw_title = Some(decoded.chars().take(MAX_TITLE_CHARS).collect());
                        }
                    } else if content_end - pos > MAX_TOKEN_BYTES {
                        truncated = true;
                    }
                    pos = after_end;
                    continue;
                }
            }

            // Metadata tags (`<meta>`)
            if !is_close && tag_name == "meta" {
                let mut key_name = "";
                let mut key_prop = "";
                let mut content = "";
                for (k, v) in &attrs {
                    if k == "name" {
                        key_name = v.as_str();
                    } else if k == "property" {
                        key_prop = v.as_str();
                    } else if k == "content" {
                        content = v.as_str();
                    }
                }
                let cleaned_content = collapse_whitespace(content);
                if !cleaned_content.is_empty() {
                    if (key_prop.eq_ignore_ascii_case("og:title")
                        || key_name.eq_ignore_ascii_case("twitter:title"))
                        && meta_title.is_none()
                    {
                        meta_title = Some(cleaned_content.chars().take(MAX_TITLE_CHARS).collect());
                    } else if (key_name.eq_ignore_ascii_case("author")
                        || key_prop.eq_ignore_ascii_case("article:author"))
                        && meta_byline.is_none()
                    {
                        meta_byline = Some(cleaned_content.chars().take(120).collect());
                    } else if key_prop.eq_ignore_ascii_case("og:site_name")
                        && meta_site.is_none()
                    {
                        meta_site = Some(cleaned_content.chars().take(120).collect());
                    }
                }
                continue;
            }

            // Void elements: NEVER push to stack
            if is_void_element(&tag_name) || (!is_close && is_self_closing) {
                if !is_skipping(&stack) {
                    if tag_name == "br" {
                        if let Some((_, _, ref mut buf)) = current_capture {
                            if capture_chars < MAX_BLOCK_CHARS {
                                buf.push(' ');
                                capture_chars += 1;
                            }
                        }
                    } else if tag_name == "hr" {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        capture_chars = 0;
                    }
                }
                continue;
            }

            if is_close {
                // Close matching tag from top if present cleanly
                if let Some(found_pos) = stack.iter().rposition(|f| f.tag == tag_name) {
                    while stack.len() > found_pos {
                        let popped = stack.pop();
                        if let Some(f) = popped {
                            match f.tag.as_str() {
                                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "blockquote"
                                | "li" | "pre" => {
                                    flush_current(
                                        &mut current_capture,
                                        &mut pending_list,
                                        &mut all_blocks,
                                        &mut truncated,
                                    );
                                }
                                "ul" | "ol" => {
                                    flush_current(
                                        &mut current_capture,
                                        &mut pending_list,
                                        &mut all_blocks,
                                        &mut truncated,
                                    );
                                    flush_list(
                                        &mut pending_list,
                                        &mut all_blocks,
                                        &mut truncated,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                }
                continue;
            }

            // Implicit closures on open tags
            if is_block_tag(&tag_name) && stack.last().is_some_and(|f| f.tag == "p") {
                stack.pop();
                flush_current(
                    &mut current_capture,
                    &mut pending_list,
                    &mut all_blocks,
                    &mut truncated,
                );
            }
            if tag_name == "li" && stack.last().is_some_and(|f| f.tag == "li") {
                stack.pop();
                flush_current(
                    &mut current_capture,
                    &mut pending_list,
                    &mut all_blocks,
                    &mut truncated,
                );
            }

            if stack.len() >= MAX_DOM_DEPTH {
                truncated = true;
                continue;
            }

            let skip_self = is_noise_tag(&tag_name)
                || attrs.iter().any(|(k, v)| {
                    k == "hidden"
                        || (k == "aria-hidden" && v.eq_ignore_ascii_case("true"))
                        || (k == "role"
                            && matches!(
                                v.to_ascii_lowercase().as_str(),
                                "navigation" | "banner" | "complementary" | "dialog"
                            ))
                        || ((k == "class" || k == "id") && has_noise_marker(v))
                });
            let parent_skip = is_skipping(&stack);
            let next_skip = parent_skip || skip_self;
            let parent_article = in_article_now(&stack);
            let next_article =
                parent_article || (!next_skip && matches!(tag_name.as_str(), "article" | "main"));
            let parent_quote = stack.last().is_some_and(|f| f.in_quote);
            let parent_pre = stack.last().is_some_and(|f| f.in_pre);
            let parent_list = stack.last().and_then(|f| f.list_kind);

            let next_list = if tag_name == "ul" {
                Some(false)
            } else if tag_name == "ol" {
                Some(true)
            } else {
                parent_list
            };

            stack.push(StackFrame {
                tag: tag_name.clone(),
                in_article: next_article,
                skip_depth: next_skip,
                in_quote: parent_quote || tag_name == "blockquote",
                in_pre: parent_pre || tag_name == "pre",
                list_kind: next_list,
            });

            if !next_skip {
                match tag_name.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        flush_list(&mut pending_list, &mut all_blocks, &mut truncated);
                        let lvl = tag_name[1..].parse::<u8>().unwrap_or(2);
                        current_capture =
                            Some((CaptureKind::Heading(lvl), next_article, String::new()));
                        capture_chars = 0;
                    }
                    "p" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        if current_capture.is_none() {
                            current_capture =
                                Some((CaptureKind::Paragraph, next_article, String::new()));
                            capture_chars = 0;
                        }
                    }
                    "blockquote" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        current_capture = Some((CaptureKind::Quote, next_article, String::new()));
                        capture_chars = 0;
                    }
                    "pre" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        current_capture = Some((CaptureKind::Code, next_article, String::new()));
                        capture_chars = 0;
                    }
                    "ul" | "ol" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        flush_list(&mut pending_list, &mut all_blocks, &mut truncated);
                        pending_list = Some((tag_name == "ol", next_article, Vec::new()));
                        capture_chars = 0;
                    }
                    "li" => {
                        flush_current(
                            &mut current_capture,
                            &mut pending_list,
                            &mut all_blocks,
                            &mut truncated,
                        );
                        current_capture =
                            Some((CaptureKind::ListItem, next_article, String::new()));
                        capture_chars = 0;
                    }
                    _ => {}
                }
            }
        } else {
            // Text slice up to next `<`
            let next_lt = bytes[pos..]
                .iter()
                .position(|&b| b == b'<')
                .map(|off| pos + off)
                .unwrap_or(bytes.len());
            let raw_text = &html[pos..next_lt];
            pos = next_lt;
            if is_skipping(&stack) {
                continue;
            }
            if let Some((_, _, ref mut buf)) = current_capture {
                let decoded = decode_entities_single_pass(raw_text);
                if capture_chars < MAX_BLOCK_CHARS {
                    let remaining = MAX_BLOCK_CHARS - capture_chars;
                    for (pushed, ch) in decoded.chars().enumerate() {
                        if pushed >= remaining {
                            truncated = true;
                            break;
                        }
                        buf.push(ch);
                        capture_chars += 1;
                    }
                } else if !decoded.is_empty() {
                    truncated = true;
                }
            } else if !raw_text.trim().is_empty()
                && stack.last().is_some_and(|f| {
                    matches!(f.tag.as_str(), "article" | "main" | "section" | "div" | "td")
                })
            {
                let decoded = decode_entities_single_pass(raw_text);
                if !decoded.trim().is_empty() {
                    let mut bounded = String::with_capacity(decoded.len().min(MAX_BLOCK_CHARS));
                    let mut cnt = 0usize;
                    for ch in decoded.chars() {
                        if cnt >= MAX_BLOCK_CHARS {
                            truncated = true;
                            break;
                        }
                        bounded.push(ch);
                        cnt += 1;
                    }
                    current_capture = Some((CaptureKind::Paragraph, in_article_now(&stack), bounded));
                    capture_chars = cnt;
                }
            }
        }
    }

    flush_current(
        &mut current_capture,
        &mut pending_list,
        &mut all_blocks,
        &mut truncated,
    );
    flush_list(&mut pending_list, &mut all_blocks, &mut truncated);

    let has_article_blocks = all_blocks.iter().any(|(in_art, _)| *in_art);
    let blocks: Vec<ReaderBlock> = all_blocks
        .into_iter()
        .filter(|(in_art, _)| !has_article_blocks || *in_art)
        .map(|(_, blk)| blk)
        .take(MAX_OUTPUT_BLOCKS)
        .collect();

    let word_count: usize = blocks
        .iter()
        .map(|b| match b {
            ReaderBlock::Heading { text, .. }
            | ReaderBlock::Paragraph { text }
            | ReaderBlock::Quote { text }
            | ReaderBlock::Code { text } => text.split_whitespace().count(),
            ReaderBlock::List { items, .. } => items
                .iter()
                .map(|item| item.split_whitespace().count())
                .sum(),
        })
        .sum();
    let reading_time_mins = ((word_count as f64) / 200.0).ceil().max(1.0) as u32;
    let title = raw_title
        .or(meta_title)
        .unwrap_or_else(|| {
            Url::parse(&clean_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_else(|| "읽기 모드".to_string())
        });

    Ok(ReaderDocument {
        title,
        byline: meta_byline,
        site_name: meta_site,
        source_url: clean_url,
        reading_time_mins,
        word_count,
        blocks,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_eligibility_allows_only_http_https() {
        assert!(is_reader_eligible_url("https://example.com/article"));
        assert!(is_reader_eligible_url("http://example.com/post?id=1"));
        assert!(!is_reader_eligible_url("chrome-extension://abc/settings.html"));
        assert!(!is_reader_eligible_url("file:///C:/secret.txt"));
        assert!(!is_reader_eligible_url("javascript:alert(1)"));
        assert!(!is_reader_eligible_url("https://example.com/\u{202E}bad"));
    }

    #[test]
    fn parser_handles_utf8_truncation_rawtext_voids_implicit_p_and_dos_tokens() {
        // 1. Multibyte Korean UTF-8 right on 1 MiB boundary -> zero panic
        let filler = "가나다라마".repeat(300_000);
        let huge_html = format!("<html><body><article><p>{filler}</p></article></body></html>");
        let huge_doc = extract_reader_document(&huge_html, "https://example.org/kr").unwrap();
        assert!(huge_doc.truncated);

        // 2. Over-32 KiB <style> and unterminated <!-- never leak raw CSS/comment text
        let big_css = "body { color: red; } ".repeat(2000);
        let css_html = format!(
            "<html><head><title>제목</title><style>{big_css}</style></head><body><article><p>본문</p><!-- unclosed comment should not leak"
        );
        let css_doc = extract_reader_document(&css_html, "https://example.org/css").unwrap();
        assert!(css_doc.truncated);
        assert_eq!(css_doc.blocks.len(), 1);
        assert_eq!(
            css_doc.blocks[0],
            ReaderBlock::Paragraph {
                text: "본문".into()
            }
        );

        // 3. Non-nesting <script> containing "<script>" string literal escapes on first </script>
        let script_html = r#"<html><body><script>const x = "<script>"; alert(1);</script><article><p>살아남은 글</p></article></body></html>"#;
        let script_doc = extract_reader_document(script_html, "https://example.org/js").unwrap();
        assert_eq!(script_doc.blocks.len(), 1);

        // 4. 200 void elements (<br>/<img>) and 100 unclosed <p> without hitting MAX_DOM_DEPTH
        let voids = "<br><img src='x.png'>".repeat(200);
        let unclosed_p = "<p>문단".repeat(100);
        let void_html = format!("<html><body><article>{voids}{unclosed_p}</article></body></html>");
        let void_doc = extract_reader_document(&void_html, "https://example.org/void").unwrap();
        assert_eq!(void_doc.blocks.len(), 100);
        assert!(!void_doc.truncated);

        // 5. 1,000 deep nested <div> -> truncated == true, zero stack overflow/panic
        let deep = format!(
            "<html><body>{}<p>Deep</p>{}</body></html>",
            "<div>".repeat(1000),
            "</div>".repeat(1000)
        );
        let deep_doc = extract_reader_document(&deep, "https://example.org/deep").unwrap();
        assert!(deep_doc.truncated);

        // 6. Precision noise token filter: keeps "reading-thread"/"header"/"shadow"/"padding", removes "ad-slot"/"ads"
        let noise_html = r#"
        <html><body>
          <article>
            <div class="reading-thread header shadow padding"><p>유효한 본문</p></div>
            <div class="ad-slot"><p>광고 문구</p></div>
            <div id="ads"><p>사라질 광고</p></div>
          </article>
        </body></html>"#;
        let noise_doc = extract_reader_document(noise_html, "https://example.org/noise").unwrap();
        assert_eq!(noise_doc.blocks.len(), 1);
        assert_eq!(
            noise_doc.blocks[0],
            ReaderBlock::Paragraph {
                text: "유효한 본문".into()
            }
        );

        // 7. Single-pass entity decoding + digit caps (&#0000...0065; ignored, &amp;lt; stays literal &lt;)
        let ent_html = r#"<html><body><article><p>&#00000000065; &amp;lt; &lt;b&gt; &#65; &#x42; <a href="https://example.org/k">링크텍스트</a></p></article></body></html>"#;
        let ent_doc = extract_reader_document(ent_html, "https://example.org/ent").unwrap();
        assert_eq!(
            ent_doc.blocks[0],
            ReaderBlock::Paragraph {
                text: "&#00000000065; &lt; <b> A B 링크텍스트".into()
            }
        );

        // 8. MEDIUM-2 / H-3 / H-4 / L-1 regressions: oversized <script> & <script/> blocked,
        //    literal `<` with apostrophe kept intact, inline/code spacing preserved, internal hosts denied.
        let pad = "a".repeat(MAX_TOKEN_BYTES + 256);
        let edge_html = format!(
            "<html><body>\
             <script data-pad=\"{pad}\">alert('leak1')</script>\
             <script/>alert('leak2')</script>\
             <article>\
               <p>if a < b and it's ok <b>나루</b>브라우저</p>\
               <pre><code><span>fn</span><span>(</span><span>x</span><span>)</span></code></pre>\
             </article></body></html>"
        );
        let edge_doc = extract_reader_document(&edge_html, "https://example.org/edge").unwrap();
        assert!(edge_doc.truncated);
        assert_eq!(edge_doc.blocks.len(), 2);
        assert_eq!(
            edge_doc.blocks[0],
            ReaderBlock::Paragraph {
                text: "if a < b and it's ok 나루브라우저".into()
            }
        );
        assert_eq!(
            edge_doc.blocks[1],
            ReaderBlock::Code {
                text: "fn(x)".into()
            }
        );
        assert!(!is_reader_eligible_url("https://naru-api.localhost/v1/state"));
        assert!(!is_reader_eligible_url("https://user:pass@example.com/a"));
    }
}
