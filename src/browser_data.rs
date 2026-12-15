//! Profile visit history and flat Netscape bookmark HTML interchange.
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::model::{Bookmark, MAX_SESSION_BOOKMARKS};

const HISTORY_VERSION: u32 = 1;
const MAX_HISTORY_ENTRIES: usize = 4096;
const MAX_HISTORY_BYTES: usize = 64 * 1024 * 1024;
const MAX_BOOKMARK_BYTES: usize = 16 * 1024 * 1024;
const MAX_URL_BYTES: usize = 8192;
const MAX_HISTORY_TITLE_BYTES: usize = 1024;
const MAX_BOOKMARK_TITLE_BYTES: usize = 8192;
const MAX_JS_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    /// Milliseconds since the Unix epoch.
    pub last_visited: u64,
    pub visit_count: u32,
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    #[serde(deserialize_with = "deserialize_visits")]
    visits: Vec<HistoryEntry>,
}

/// One writer per profile. Failed mutations leave disk and memory unchanged.
pub struct HistoryStore {
    path: PathBuf,
    data: HistoryFile,
}

impl HistoryStore {
    pub fn len(&self) -> usize {
        self.data.visits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.visits.is_empty()
    }

    /// Malformed, oversized and unsupported files fail without replacement.
    pub fn open(profile: &Path) -> Result<Self, String> {
        let path = profile.join("history.json");
        let invalid = |reason: &str| {
            format!(
                "방문 기록 파일을 불러올 수 없습니다. 원본을 보존합니다 ({}): {reason}",
                path.display()
            )
        };
        let data = if let Some(bytes) = read_limited(&path, MAX_HISTORY_BYTES, "방문 기록")? {
            let saved: HistoryFile =
                serde_json::from_slice(&bytes).map_err(|error| invalid(&error.to_string()))?;
            if saved.version != HISTORY_VERSION {
                return Err(invalid("지원하지 않는 파일 버전입니다."));
            }
            let mut urls = HashSet::new();
            for entry in &saved.visits {
                if entry.visit_count == 0
                    || entry.last_visited > MAX_JS_INTEGER
                    || entry.title.trim().is_empty()
                    || entry.title.len() > MAX_HISTORY_TITLE_BYTES
                    || canonical_web_url(&entry.url).as_deref() != Some(entry.url.as_str())
                    || !urls.insert(entry.url.as_str())
                {
                    return Err(invalid("올바르지 않거나 중복된 방문 항목입니다."));
                }
            }
            if saved
                .visits
                .windows(2)
                .any(|p| visit_order(&p[0], &p[1]).is_gt())
            {
                return Err(invalid("방문 항목의 정렬 순서가 올바르지 않습니다."));
            }
            saved
        } else {
            HistoryFile {
                version: HISTORY_VERSION,
                visits: Vec::new(),
            }
        };
        Ok(Self { path, data })
    }

    /// Record one successful, completed top-level navigation at its final URL.
    /// Call once per navigation ID; omit redirect hops, failed loads and
    /// restored placeholders. Repeated completed navigations (also reloads)
    /// count separately. Canonical URLs share one entry; query and fragment
    /// remain part of its key. Returns false when the store did not change.
    pub fn record_visit(
        &mut self,
        url: &str,
        title: &str,
        visited_at: u64,
    ) -> Result<bool, String> {
        let Some(url) = canonical_web_url(url) else {
            return Ok(false);
        };
        if visited_at > MAX_JS_INTEGER {
            return Err("방문 시각이 지원 범위를 넘습니다.".into());
        }
        let mut next = self.data.visits.clone();
        let title = history_title(title);
        if let Some(entry) = next.iter_mut().find(|entry| entry.url == url) {
            entry.visit_count = entry.visit_count.saturating_add(1);
            if visited_at >= entry.last_visited {
                entry.last_visited = visited_at;
                if !title.is_empty() {
                    entry.title = title;
                }
            }
        } else {
            next.push(HistoryEntry {
                title: if title.is_empty() {
                    history_title(&url)
                } else {
                    title
                },
                url,
                last_visited: visited_at,
                visit_count: 1,
            });
        }
        next.sort_unstable_by(visit_order);
        next.truncate(MAX_HISTORY_ENTRIES);
        if next == self.data.visits {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    /// Update a recorded document's title without changing visit time or count.
    pub fn update_title(&mut self, url: &str, title: &str) -> Result<bool, String> {
        let Some(url) = canonical_web_url(url) else {
            return Ok(false);
        };
        let title = history_title(title);
        let Some(index) = self
            .data
            .visits
            .iter()
            .position(|entry| entry.url == url && entry.title != title && !title.is_empty())
        else {
            return Ok(false);
        };
        let mut next = self.data.visits.clone();
        next[index].title = title;
        self.commit(next)?;
        Ok(true)
    }

    /// Case-insensitive substring search over title and URL, newest first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<HistoryEntry> {
        let query = query.trim().to_lowercase();
        self.data
            .visits
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.title.to_lowercase().contains(&query)
                    || entry.url.to_lowercase().contains(&query)
            })
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn remove_url(&mut self, url: &str) -> Result<bool, String> {
        let Some(url) = canonical_web_url(url) else {
            return Ok(false);
        };
        self.remove_matching(|entry| entry.url == url)
            .map(|removed| removed != 0)
    }

    /// Delete URL entries whose latest visit is in [start, end). None means
    /// open. Individual older timestamps are not retained in this store.
    pub fn clear(&mut self, start: Option<u64>, end: Option<u64>) -> Result<usize, String> {
        if matches!((start, end), (Some(start), Some(end)) if start > end) {
            return Err("방문 기록 삭제 범위가 올바르지 않습니다.".into());
        }
        self.remove_matching(|entry| {
            start.is_none_or(|start| entry.last_visited >= start)
                && end.is_none_or(|end| entry.last_visited < end)
        })
    }

    fn remove_matching(
        &mut self,
        matches: impl Fn(&HistoryEntry) -> bool,
    ) -> Result<usize, String> {
        let next: Vec<_> = self
            .data
            .visits
            .iter()
            .filter(|entry| !matches(entry))
            .cloned()
            .collect();
        let removed = self.data.visits.len() - next.len();
        if removed != 0 {
            self.commit(next)?;
        }
        Ok(removed)
    }

    fn commit(&mut self, visits: Vec<HistoryEntry>) -> Result<(), String> {
        let next = HistoryFile {
            version: HISTORY_VERSION,
            visits,
        };
        let mut bytes = BoundedBuffer::new(MAX_HISTORY_BYTES);
        serde_json::to_writer(&mut bytes, &next)
            .map_err(|error| format!("방문 기록을 직렬화하지 못했습니다: {error}"))?;
        write_atomic(&self.path, &bytes.bytes, "방문 기록", true)?;
        self.data = next;
        Ok(())
    }
}

fn visit_order(a: &HistoryEntry, b: &HistoryEntry) -> std::cmp::Ordering {
    b.last_visited
        .cmp(&a.last_visited)
        .then_with(|| a.url.cmp(&b.url))
}

fn history_title(title: &str) -> String {
    let title = title.trim();
    title[..title.floor_char_boundary(MAX_HISTORY_TITLE_BYTES)]
        .trim_end()
        .to_owned()
}

fn deserialize_visits<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<HistoryEntry>, D::Error> {
    struct VisitsVisitor;
    impl<'de> serde::de::Visitor<'de> for VisitsVisitor {
        type Value = Vec<HistoryEntry>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "at most {MAX_HISTORY_ENTRIES} visits")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut visits = Vec::new();
            while visits.len() < MAX_HISTORY_ENTRIES {
                let Some(entry) = sequence.next_element()? else {
                    return Ok(visits);
                };
                visits.push(entry);
            }
            if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom("방문 기록 항목이 너무 많습니다."));
            }
            Ok(visits)
        }
    }
    deserializer.deserialize_seq(VisitsVisitor)
}

fn canonical_web_url(input: &str) -> Option<String> {
    if input.len() > MAX_URL_BYTES || input.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let normalized = url.to_string();
    (normalized.len() <= MAX_URL_BYTES).then_some(normalized)
}

/// Import UTF-8 Netscape bookmarks. Only HTTP(S) links are accepted; folder
/// contents are flattened in source order, with the first name for a
/// canonical URL winning. The input file is opened only for reading.
/// Semicolon-terminated decimal, hexadecimal, and common named entities
/// are decoded; unknown named entities remain literal.
pub fn import_bookmarks(path: &Path) -> Result<Vec<Bookmark>, String> {
    let bytes = read_limited(path, MAX_BOOKMARK_BYTES, "북마크 HTML")?
        .ok_or_else(|| format!("북마크 HTML 파일이 없습니다 ({}).", path.display()))?;
    let source = std::str::from_utf8(&bytes)
        .map_err(|_| "북마크 HTML 파일을 UTF-8로 읽을 수 없습니다.".to_string())?;
    parse_bookmarks(source)
}

/// Export UTF-8, flat Netscape bookmark HTML. The browser's internal
/// about:blank bookmark is omitted because it is not a portable web page.
pub fn export_bookmarks(path: &Path, bookmarks: &[Bookmark]) -> Result<(), String> {
    export_to(path, bookmarks, true)
}

/// Publish a new export atomically, refusing an existing destination even if
/// another process creates it while the HTML is being prepared.
pub fn export_new_bookmarks(path: &Path, bookmarks: &[Bookmark]) -> Result<(), String> {
    export_to(path, bookmarks, false)
}

fn export_to(path: &Path, bookmarks: &[Bookmark], replace: bool) -> Result<(), String> {
    if bookmarks.len() > MAX_SESSION_BOOKMARKS {
        return Err("내보낼 북마크가 너무 많습니다.".into());
    }
    let mut html = BoundedBuffer::new(MAX_BOOKMARK_BYTES);
    encode_bookmarks(&mut html, bookmarks)
        .map_err(|error| format!("북마크 HTML을 만들지 못했습니다: {error}"))?;
    write_atomic(path, &html.bytes, "북마크 HTML", replace)
}

fn encode_bookmarks(html: &mut impl Write, bookmarks: &[Bookmark]) -> io::Result<()> {
    html.write_all(
        b"<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
          <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
          <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    )?;
    for bookmark in bookmarks {
        if bookmark.url.eq_ignore_ascii_case("about:blank") {
            continue;
        }
        let url = canonical_web_url(&bookmark.url).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "지원하지 않는 북마크 주소입니다.",
            )
        })?;
        if bookmark.title.len() > MAX_BOOKMARK_TITLE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "북마크 이름이 너무 깁니다.",
            ));
        }
        html.write_all(b"    <DT><A HREF=\"")?;
        write_escaped(html, &url)?;
        html.write_all(b"\">")?;
        write_escaped(html, &bookmark.title)?;
        html.write_all(b"</A>\n")?;
    }
    html.write_all(b"</DL><p>\n")
}

fn parse_bookmarks(source: &str) -> Result<Vec<Bookmark>, String> {
    let malformed = || "올바른 Netscape 북마크 HTML 파일이 아닙니다.".to_string();
    if source.len() > MAX_BOOKMARK_BYTES {
        return Err(size_error("북마크 HTML", MAX_BOOKMARK_BYTES));
    }
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut saw_header = false;
    let mut saw_list = false;
    let mut list_depth: usize = 0;
    let mut saw_entry = false;
    let mut in_dt = false;
    let mut anchor: Option<(Option<String>, String)> = None;
    let mut rest = source;

    while !rest.is_empty() {
        let Some(tag_start) = rest.find('<') else {
            add_anchor_text(&mut anchor, rest)?;
            break;
        };
        add_anchor_text(&mut anchor, &rest[..tag_start])?;
        rest = &rest[tag_start..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            let end = comment.find("-->").ok_or_else(malformed)?;
            rest = &comment[end + 3..];
            continue;
        }
        let closing = rest.as_bytes().get(1) == Some(&b'/');
        let name_start = if closing { 2 } else { 1 };
        let next = rest.as_bytes().get(name_start);
        if !next.is_some_and(u8::is_ascii_alphabetic) && next != Some(&b'!') {
            add_anchor_text(&mut anchor, "<")?;
            rest = &rest[1..];
            continue;
        }
        let end = tag_end(rest).ok_or_else(malformed)?;
        let tag = &rest[name_start..end];
        rest = &rest[end + 1..];
        let name_end = tag
            .bytes()
            .position(|b| html_space(b) || b == b'/')
            .unwrap_or(tag.len());
        let (name, attrs) = tag.split_at(name_end);
        if !closing && name.eq_ignore_ascii_case("!doctype") {
            saw_header |= attrs
                .trim()
                .eq_ignore_ascii_case("NETSCAPE-Bookmark-file-1");
        } else if name.eq_ignore_ascii_case("dl")
            || name.eq_ignore_ascii_case("dt")
            || name.eq_ignore_ascii_case("dd")
            || name.eq_ignore_ascii_case("h3")
        {
            if anchor.is_some() {
                return Err(malformed());
            }
            if name.eq_ignore_ascii_case("dl") {
                if closing {
                    list_depth = list_depth.checked_sub(1).ok_or_else(malformed)?;
                } else {
                    saw_list = true;
                    list_depth += 1;
                }
            }
            in_dt = !closing && name.eq_ignore_ascii_case("dt");
        } else if name.eq_ignore_ascii_case("a") && in_dt {
            if closing {
                if let Some((Some(url), title)) = anchor.take() {
                    if seen.insert(url.clone()) {
                        if result.len() == MAX_SESSION_BOOKMARKS {
                            return Err("가져올 북마크가 너무 많습니다.".into());
                        }
                        result.push(Bookmark {
                            title: if title.trim().is_empty() {
                                url.clone()
                            } else {
                                title
                            },
                            url,
                        });
                    }
                }
            } else {
                if anchor.is_some() {
                    return Err(malformed());
                }
                let href = find_href(attrs);
                saw_entry |= href.is_some();
                let url = href
                    .filter(|value| value.len() <= MAX_URL_BYTES * 12)
                    .and_then(|value| canonical_web_url(decode_entities(value).trim()));
                anchor = Some((url, String::new()));
            }
        } else if !closing
            && ["script", "style", "title", "textarea"]
                .iter()
                .any(|raw| name.eq_ignore_ascii_case(raw))
        {
            rest = skip_raw_element(rest, name).ok_or_else(malformed)?;
        }
    }
    if anchor.is_some() || list_depth != 0 || !(saw_entry || saw_header && saw_list) {
        return Err(malformed());
    }
    Ok(result)
}

fn html_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn tag_end(source: &str) -> Option<usize> {
    let mut quote = None;
    for (index, byte) in source.bytes().enumerate().skip(1) {
        if let Some(current) = quote {
            if byte == current {
                quote = None;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
        } else if byte == b'>' {
            return Some(index);
        }
    }
    None
}

fn skip_raw_element<'a>(mut rest: &'a str, name: &str) -> Option<&'a str> {
    while let Some(start) = rest.find("</") {
        rest = &rest[start + 2..];
        if rest
            .as_bytes()
            .get(..name.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(name.as_bytes()))
            && rest
                .as_bytes()
                .get(name.len())
                .is_some_and(|b| html_space(*b) || matches!(*b, b'/' | b'>'))
        {
            let end = rest.find('>')?;
            return Some(&rest[end + 1..]);
        }
    }
    None
}

fn find_href(mut attrs: &str) -> Option<&str> {
    let whitespace = |c: char| c.is_ascii() && html_space(c as u8);
    while !attrs.is_empty() {
        attrs = attrs.trim_start_matches(whitespace);
        if attrs.is_empty() || attrs.starts_with('/') {
            break;
        }
        let end = attrs
            .bytes()
            .position(|b| html_space(b) || matches!(b, b'=' | b'/'))
            .unwrap_or(attrs.len());
        let (name, tail) = attrs.split_at(end);
        let tail = tail.trim_start_matches(whitespace);
        let Some(tail) = tail.strip_prefix('=') else {
            attrs = tail;
            continue;
        };
        let tail = tail.trim_start_matches(whitespace);
        let Some(first) = tail.as_bytes().first().copied() else {
            return name.eq_ignore_ascii_case("href").then_some("");
        };
        let (value, remaining) = if matches!(first, b'"' | b'\'') {
            let quoted = &tail[1..];
            let end = quoted.find(char::from(first))?;
            (&quoted[..end], &quoted[end + 1..])
        } else {
            let end = tail.bytes().position(html_space).unwrap_or(tail.len());
            tail.split_at(end)
        };
        if name.eq_ignore_ascii_case("href") {
            return Some(value);
        }
        attrs = remaining;
    }
    None
}

fn add_anchor_text(
    anchor: &mut Option<(Option<String>, String)>,
    text: &str,
) -> Result<(), String> {
    if let Some((Some(_), title)) = anchor {
        let available = MAX_BOOKMARK_TITLE_BYTES - title.len();
        if text.len() > available * 32 {
            return Err("북마크 이름이 너무 깁니다.".into());
        }
        let decoded = decode_entities(text);
        if decoded.len() > available {
            return Err("북마크 이름이 너무 깁니다.".into());
        }
        title.push_str(&decoded);
    }
    Ok(())
}

/// Decode semicolon-terminated numeric and common named HTML references.
/// Unrecognized names remain literal rather than losing text.
fn decode_entities(mut source: &str) -> String {
    let mut output = String::with_capacity(source.len());
    while let Some(amp) = source.find('&') {
        output.push_str(&source[..amp]);
        source = &source[amp + 1..];
        let end = source
            .bytes()
            .take(32)
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'#' | b';'))
            .position(|b| b == b';');
        if let Some((end, decoded)) =
            end.and_then(|end| decode_reference(&source[..end]).map(|ch| (end, ch)))
        {
            output.push(decoded);
            source = &source[end + 1..];
        } else {
            output.push('&');
        }
    }
    output.push_str(source);
    output
}

fn decode_reference(reference: &str) -> Option<char> {
    if let Some(number) = reference.strip_prefix('#') {
        let (digits, radix) = number
            .strip_prefix(['x', 'X'])
            .map_or((number, 10), |digits| (digits, 16));
        if digits.is_empty()
            || !digits.bytes().all(|b| {
                if radix == 16 {
                    b.is_ascii_hexdigit()
                } else {
                    b.is_ascii_digit()
                }
            })
        {
            return None;
        }
        let value = u32::from_str_radix(digits, radix).unwrap_or(u32::MAX);
        return Some(match value {
            0 => '\u{fffd}',
            0x80..=0x9f => [
                '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}',
                'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›',
                'œ', '\u{9d}', 'ž', 'Ÿ',
            ][(value - 0x80) as usize],
            _ => char::from_u32(value).unwrap_or('\u{fffd}'),
        });
    }
    Some(match reference {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "nbsp" | "NonBreakingSpace" => '\u{a0}',
        "Tab" => '\t',
        "NewLine" => '\n',
        "colon" => ':',
        "sol" => '/',
        "copy" | "COPY" => '©',
        "reg" | "REG" => '®',
        "trade" => '™',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "laquo" => '«',
        "raquo" => '»',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "middot" => '·',
        "eacute" => 'é',
        "Eacute" => 'É',
        "aacute" => 'á',
        "Aacute" => 'Á',
        "ouml" => 'ö',
        "Ouml" => 'Ö',
        "uuml" => 'ü',
        "Uuml" => 'Ü',
        "szlig" => 'ß',
        _ => return None,
    })
}

fn write_escaped(writer: &mut impl Write, text: &str) -> io::Result<()> {
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let replacement = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&#39;",
            '\0' => "&#xfffd;",
            _ => continue,
        };
        writer.write_all(&text.as_bytes()[start..index])?;
        writer.write_all(replacement.as_bytes())?;
        start = index + ch.len_utf8();
    }
    writer.write_all(&text.as_bytes()[start..])
}

fn size_error(label: &str, limit: usize) -> String {
    format!(
        "{label} 파일의 {} MiB 상한을 넘었습니다.",
        limit / (1024 * 1024)
    )
}

fn read_limited(path: &Path, limit: usize, label: &str) -> Result<Option<Vec<u8>>, String> {
    let failure = |error: io::Error| {
        format!(
            "{label} 파일을 읽지 못했습니다 ({}): {error}",
            path.display()
        )
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failure(error)),
    };
    let metadata = file.metadata().map_err(failure)?;
    if !metadata.is_file() {
        return Err(format!(
            "{label} 입력 경로가 일반 파일이 아닙니다 ({}).",
            path.display()
        ));
    }
    if metadata.len() > limit as u64 {
        return Err(size_error(label, limit));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failure)?;
    if bytes.len() > limit {
        return Err(size_error(label, limit));
    }
    Ok(Some(bytes))
}

struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl BoundedBuffer {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "파일 크기 상한을 넘었습니다.",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8], label: &str, replace: bool) -> Result<(), String> {
    let failure = |error: io::Error| {
        format!(
            "{label} 파일을 저장하지 못했습니다. 이전 파일을 보존합니다 ({}): {error}",
            path.display()
        )
    };
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory).map_err(failure)?;
    let temporary = directory.join(format!(".naru-data-{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(failure)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|()| replace_file(&temporary, path, replace)) {
        let _ = fs::remove_file(temporary);
        return Err(failure(error));
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let encode = |path: &Path| {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "파일 경로에 NUL 문자가 있습니다.",
            ));
        }
        wide.push(0);
        Ok(wide)
    };
    let source = encode(source)?;
    let target = encode(target)?;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    // The sibling paths are NUL-terminated and valid for the duration of the call.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_WRITE_THROUGH
                | if replace {
                    MOVEFILE_REPLACE_EXISTING
                } else {
                    0
                },
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(source, target)
    } else {
        fs::hard_link(source, target)?;
        let _ = fs::remove_file(source);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("naru-browser-data-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            for name in ["history.json", "bookmarks.html", "oversized.html"] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn new_export_refuses_to_replace_an_existing_file() {
        let directory = TestDirectory::new();
        let path = directory.0.join("bookmarks.html");
        let bookmarks = vec![Bookmark {
            title: "원래 이름".into(),
            url: "https://example.com/".into(),
        }];
        export_new_bookmarks(&path, &bookmarks).unwrap();
        let first = fs::read(&path).unwrap();
        assert!(export_new_bookmarks(&path, &[]).is_err());
        assert_eq!(fs::read(&path).unwrap(), first);
        assert_eq!(import_bookmarks(&path).unwrap()[0].title, "원래 이름");
    }

    #[test]
    fn history_reopens_searches_and_deletes_by_url_and_range() {
        let directory = TestDirectory::new();
        let profile = &directory.0;
        let mut history = HistoryStore::open(profile).unwrap();
        assert!(!history.record_visit("about:blank", "New tab", 5).unwrap());
        assert!(history
            .record_visit("HTTPS://EXAMPLE.COM:443/news", "", 10)
            .unwrap());
        assert!(history
            .record_visit("https://other.test/", "분류", 20)
            .unwrap());
        assert!(history
            .record_visit("https://example.com/news", "한글 News", 30)
            .unwrap());
        assert!(history
            .update_title("https://example.com/news", "한글 News 최신")
            .unwrap());
        assert!(history
            .record_visit("https://example.com/news", "Old event", 15)
            .unwrap());
        drop(history);

        let mut history = HistoryStore::open(profile).unwrap();
        let entries = history.search("", 8);
        assert_eq!(entries[0].title, "한글 News 최신");
        assert_eq!(entries[0].visit_count, 3);
        assert_eq!(entries[0].last_visited, 30);
        assert_eq!(entries[1].last_visited, 20);
        assert_eq!(history.search("NEWS", 1), vec![entries[0].clone()]);
        assert_eq!(history.search("OTHER.TEST", 8), vec![entries[1].clone()]);
        assert_eq!(history.clear(Some(20), Some(30)).unwrap(), 1);
        assert_eq!(history.search("", 8), vec![entries[0].clone()]);
        assert!(history.remove_url("HTTPS://EXAMPLE.COM:443/news").unwrap());
        assert!(HistoryStore::open(profile)
            .unwrap()
            .search("", 8)
            .is_empty());
    }

    #[test]
    fn history_preserves_invalid_files_and_rolls_back_failed_writes() {
        let directory = TestDirectory::new();
        let path = directory.0.join("history.json");
        for invalid in [b"{truncated".as_slice(), br#"{"version":2,"visits":[]}"#] {
            fs::write(&path, invalid).unwrap();
            assert!(HistoryStore::open(&directory.0).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        fs::remove_file(&path).unwrap();
        let mut history = HistoryStore::open(&directory.0).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(history
            .record_visit("https://example.com/", "Test", 1)
            .is_err());
        assert!(history.search("", 10).is_empty());
        assert!(path.is_dir());
        fs::remove_dir(path).unwrap();
    }

    #[test]
    fn history_capacity_keeps_latest_entries() {
        let directory = TestDirectory::new();
        let profile = &directory.0;
        let mut history = HistoryStore::open(profile).unwrap();
        let entries: Vec<_> = (0..MAX_HISTORY_ENTRIES as u64)
            .rev()
            .map(|id| HistoryEntry {
                url: format!("https://example.com/{id}"),
                title: format!("Page {id}"),
                last_visited: id + 1,
                visit_count: 1,
            })
            .collect();
        history.commit(entries).unwrap();
        assert!(!history
            .record_visit("https://outside.test/", "Old", 0)
            .unwrap());
        assert!(history
            .record_visit("https://new.test/", "New", MAX_HISTORY_ENTRIES as u64 + 1)
            .unwrap());
        let entries = HistoryStore::open(profile)
            .unwrap()
            .search("", MAX_HISTORY_ENTRIES + 1);
        assert_eq!(entries.len(), MAX_HISTORY_ENTRIES);
        assert_eq!(entries[0].url, "https://new.test/");
        assert_eq!(entries.last().unwrap().url, "https://example.com/1");
    }

    #[test]
    fn netscape_fixture_is_flattened_with_safe_entities_and_exact_names() {
        let source = r#"<!DoCtYpE NETSCAPE-Bookmark-file-1>
<DL><p><DT><H3>Folder</H3><DL>
<dT><a aDd_DaTe=10 HrEf='HTTPS://EXAMPLE.com/?a=1&amp;b=2#test'>  Caf&eacute; &amp; &#xD55C;&#44544; &quot; &unknown;  </A>
<DT><A HREF=https://two.test>둘 <B>&#x1f642;</B> &gt; one</a>
<DT><A HREF="https://example.com/?a=1&amp;b=2#test">duplicate</A>
<DT><A HREF="java&#x73;cript:alert(1)">unsafe</A>
<DT><A HREF="DaTa:text/html,foo">unsafe</A>
<DT><A HREF="file:///C:/example">unsafe</A>
<DT><A HREF="https://user:pass@secret.test">unsafe</A>
<!-- <DT><A HREF="https://comment.test">hidden</A> -->
<SCRIPT>const html = '<DT><A HREF="https://script.test">hidden</A>';</SCRIPT>
</DL></DL>"#;
        let imported = parse_bookmarks(source).unwrap();
        assert_eq!(imported.len(), 2);
        assert_eq!(imported[0].title, "  Café & 한글 \" &unknown;  ");
        assert_eq!(imported[0].url, "https://example.com/?a=1&b=2#test");
        assert_eq!(imported[1].title, "둘 🙂 > one");
        assert_eq!(imported[1].url, "https://two.test/");

        let directory = TestDirectory::new();
        let path = directory.0.join("bookmarks.html");
        fs::write(&path, source).unwrap();
        assert_eq!(import_bookmarks(&path).unwrap().len(), 2);
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        export_bookmarks(&path, &imported).unwrap();
        let encoded = fs::read_to_string(&path).unwrap();
        assert!(encoded.contains("a=1&amp;b=2"));
        assert!(encoded.contains("&quot; &amp;unknown;"));
        let round_trip = import_bookmarks(&path).unwrap();
        for (expected, actual) in imported.iter().zip(round_trip.iter()) {
            assert_eq!(expected.title, actual.title);
            assert_eq!(expected.url, actual.url);
        }
        assert_eq!(round_trip.len(), imported.len());
    }

    #[test]
    fn bookmark_limits_and_malformed_input_fail_without_replacing_files() {
        assert!(parse_bookmarks("<html>not a bookmark file</html>").is_err());
        assert!(parse_bookmarks("<!DOCTYPE NETSCAPE-Bookmark-file-1><DL>").is_err());
        assert!(parse_bookmarks("<DL><DT><A HREF=\"https://valid.test/").is_err());
        assert!(parse_bookmarks("<DL><DT><A HREF=https://valid.test/>unfinished").is_err());
        assert!(
            parse_bookmarks("<!DOCTYPE NETSCAPE-Bookmark-file-1><DL></DL>")
                .unwrap()
                .is_empty()
        );

        let directory = TestDirectory::new();
        let path = directory.0.join("oversized.html");
        File::create(&path)
            .unwrap()
            .set_len(MAX_BOOKMARK_BYTES as u64 + 1)
            .unwrap();
        assert!(import_bookmarks(&path).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            MAX_BOOKMARK_BYTES as u64 + 1
        );
        let destination = directory.0.join("bookmarks.html");
        fs::write(&destination, b"previous").unwrap();
        assert!(export_bookmarks(
            &destination,
            &[Bookmark {
                url: "javascript:alert(1)".into(),
                title: "Invalid".into(),
            }],
        )
        .is_err());
        assert_eq!(fs::read(destination).unwrap(), b"previous");
    }
}
