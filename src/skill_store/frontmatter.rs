//! The frontmatter of a `SKILL.md`: a small reader of the part of YAML that
//! skills use (docs/CEF_R7_SKILLS.md, 1). There is no YAML crate; what the
//! reader does not know (block scalars, flow maps, anchors, a second level of
//! nesting, a key twice) is a parse failure, matching strict frontmatter schema validation.

/// A scalar and whether it was quoted (a quoted `true` is a string).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Scalar {
    text: String,
    quoted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Scalar(Scalar),
    List(Vec<Scalar>),
    Map(Vec<(String, Value)>),
}

/// The fields of a skill that Naru reads; others are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frontmatter {
    /// Empty when the file has none: the folder name is used then.
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub disabled: bool,
    pub platform: Option<Vec<String>>,
    pub site_specific: bool,
    pub agents: Option<Vec<String>>,
    pub settings_gate: Option<String>,
    pub internal: bool,
    pub keywords: Vec<String>,
    pub urls: Vec<String>,
    pub page_scripts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub meta: Frontmatter,
    pub body: String,
}

/// Where the frontmatter block of a text is.
pub struct Split<'a> {
    pub yaml: &'a str,
    pub body: &'a str,
    /// Byte range of the lines between the two `---` lines.
    pub yaml_range: (usize, usize),
}

/// The text between a first `---` line and the next one. `None` when the
/// text does not open with the block or the block is not closed.
pub fn split(text: &str) -> Option<Split<'_>> {
    let text_start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut offset = text_start;
    let mut lines = text[text_start..].split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    offset += first.len();
    let yaml_start = offset;
    for line in lines {
        if line.trim_end() == "---" {
            return Some(Split {
                yaml: &text[yaml_start..offset],
                body: &text[offset + line.len()..],
                yaml_range: (yaml_start, offset),
            });
        }
        offset += line.len();
    }
    None
}

/// Reads a `SKILL.md`. When the first try fails the unquoted values of
/// `name`, `description` and `icon` are quoted and it is tried once more.
pub fn parse_skill_md(text: &str) -> Option<Parsed> {
    let parts = split(text)?;
    let meta = parse_yaml(parts.yaml).or_else(|| parse_yaml(&quote_unquoted(parts.yaml)))?;
    Some(Parsed {
        meta,
        body: parts.body.to_owned(),
    })
}

/// A value such as `description: Use it: now` is not valid YAML; quoting it
/// is what the second try is for.
fn quote_unquoted(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len() + 16);
    for line in yaml.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        let ending = &line[content.len()..];
        let quoted = ["name", "description", "icon"].iter().find_map(|key| {
            let value = content.strip_prefix(key)?.strip_prefix(':')?;
            let value = value.trim();
            let first = value.chars().next()?;
            (first != '"' && first != '\'').then(|| {
                let json = serde_json::to_string(value).unwrap_or_default();
                format!("{key}: {json}{ending}")
            })
        });
        match quoted {
            Some(fixed) => out.push_str(&fixed),
            None => out.push_str(line),
        }
    }
    out
}

struct Line<'a> {
    indent: usize,
    text: &'a str,
}

fn parse_yaml(yaml: &str) -> Option<Frontmatter> {
    let mut lines = Vec::new();
    for raw in yaml.lines() {
        let trimmed = raw.trim_start_matches([' ', '\t']);
        let indent = raw.len() - trimmed.len();
        if raw[..indent].contains('\t') {
            return None;
        }
        let text = trimmed.trim_end();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        lines.push(Line { indent, text });
    }
    let mut pos = 0;
    let map = parse_map(&lines, &mut pos, 0, 0)?;
    if pos != lines.len() {
        return None;
    }
    typed(&map)
}

fn parse_map(
    lines: &[Line<'_>],
    pos: &mut usize,
    indent: usize,
    depth: u8,
) -> Option<Vec<(String, Value)>> {
    let mut map: Vec<(String, Value)> = Vec::new();
    while *pos < lines.len() && lines[*pos].indent == indent {
        let text = lines[*pos].text;
        if is_item(text) {
            return None;
        }
        let (key, rest) = split_key(text)?;
        *pos += 1;
        let value = if !rest.is_empty() {
            parse_value(rest)?
        } else if *pos < lines.len() && lines[*pos].indent > indent {
            let child = lines[*pos].indent;
            if is_item(lines[*pos].text) {
                Value::List(parse_list(lines, pos, child)?)
            } else if depth == 0 {
                Value::Map(parse_map(lines, pos, child, 1)?)
            } else {
                // Only one level of nesting is read.
                return None;
            }
        } else if *pos < lines.len() && lines[*pos].indent == indent && is_item(lines[*pos].text) {
            Value::List(parse_list(lines, pos, indent)?)
        } else {
            Value::Scalar(Scalar {
                text: String::new(),
                quoted: false,
            })
        };
        if map.iter().any(|(known, _)| *known == key) {
            return None;
        }
        map.push((key, value));
    }
    if *pos < lines.len() && lines[*pos].indent > indent {
        return None;
    }
    Some(map)
}

fn is_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

fn parse_list(lines: &[Line<'_>], pos: &mut usize, indent: usize) -> Option<Vec<Scalar>> {
    let mut items = Vec::new();
    while *pos < lines.len() && lines[*pos].indent == indent && is_item(lines[*pos].text) {
        items.push(parse_scalar(lines[*pos].text[1..].trim())?);
        *pos += 1;
    }
    if *pos < lines.len() && lines[*pos].indent > indent {
        return None;
    }
    Some(items)
}

/// `key: rest` at the first colon that is followed by a space or ends the line.
fn split_key(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let colon = (0..bytes.len())
        .find(|&i| bytes[i] == b':' && (i + 1 == bytes.len() || bytes[i + 1] == b' '))?;
    let key = text[..colon].trim();
    let valid = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    valid.then(|| (key.to_owned(), text[colon + 1..].trim()))
}

fn parse_value(raw: &str) -> Option<Value> {
    if raw.starts_with('[') {
        return parse_flow_list(raw).map(Value::List);
    }
    parse_scalar(raw).map(Value::Scalar)
}

fn parse_flow_list(raw: &str) -> Option<Vec<Scalar>> {
    let inner = raw.strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut pieces = Vec::new();
    for (index, c) in inner.char_indices() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                ',' => {
                    pieces.push(&inner[start..index]);
                    start = index + 1;
                }
                _ => {}
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    pieces.push(&inner[start..]);
    let last = pieces.len() - 1;
    for (index, piece) in pieces.into_iter().enumerate() {
        let piece = piece.trim();
        if piece.is_empty() {
            // `[]` and a trailing comma are fine; a hole is not.
            if index == last {
                continue;
            }
            return None;
        }
        items.push(parse_scalar(piece)?);
    }
    Some(items)
}

fn parse_scalar(raw: &str) -> Option<Scalar> {
    let raw = raw.trim();
    let first = raw.chars().next();
    match first {
        Some('"') => {
            let end = closing_double_quote(raw)?;
            let text: String = serde_json::from_str(&raw[..=end]).ok()?;
            only_comment_after(&raw[end + 1..])?;
            Some(Scalar { text, quoted: true })
        }
        Some('\'') => {
            let (text, end) = single_quoted(raw)?;
            only_comment_after(&raw[end..])?;
            Some(Scalar { text, quoted: true })
        }
        Some('#') | None => Some(Scalar {
            text: String::new(),
            quoted: false,
        }),
        Some(c) => {
            if "[]{}&*!|>%@`".contains(c) {
                return None;
            }
            let text = match raw.find(" #") {
                Some(at) => raw[..at].trim_end(),
                None => raw,
            };
            if text.contains(": ") || text.ends_with(':') {
                return None;
            }
            Some(Scalar {
                text: text.to_owned(),
                quoted: false,
            })
        }
    }
}

fn closing_double_quote(raw: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, c) in raw.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some(index);
        }
    }
    None
}

/// The text of a `'...'` string and the byte index after its closing quote.
fn single_quoted(raw: &str) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut chars = raw.char_indices().skip(1).peekable();
    while let Some((index, c)) = chars.next() {
        if c == '\'' {
            if let Some((_, '\'')) = chars.peek() {
                text.push('\'');
                chars.next();
            } else {
                return Some((text, index + 1));
            }
        } else {
            text.push(c);
        }
    }
    None
}

fn only_comment_after(rest: &str) -> Option<()> {
    let rest = rest.trim();
    (rest.is_empty() || rest.starts_with('#')).then_some(())
}

// ---------------------------------------------------------------- typed

fn find<'a>(map: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn string(value: &Value) -> Option<String> {
    match value {
        Value::Scalar(scalar) => Some(scalar.text.clone()),
        _ => None,
    }
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Scalar(Scalar {
            text,
            quoted: false,
        }) => match text.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// A list, or one scalar taken as a list of one.
fn strings(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::List(items) => Some(items.iter().map(|s| s.text.clone()).collect()),
        Value::Scalar(scalar) if scalar.text.is_empty() => Some(Vec::new()),
        Value::Scalar(scalar) => Some(vec![scalar.text.clone()]),
        Value::Map(_) => None,
    }
}

fn typed(map: &[(String, Value)]) -> Option<Frontmatter> {
    let mut meta = Frontmatter {
        // The description is required; the name falls back to the folder.
        description: string(find(map, "description")?)?,
        ..Frontmatter::default()
    };
    if let Some(value) = find(map, "name") {
        meta.name = string(value)?.trim().to_owned();
    }
    if let Some(value) = find(map, "icon") {
        let icon = string(value)?;
        meta.icon = (!icon.is_empty()).then_some(icon);
    }
    if let Some(value) = find(map, "disabled") {
        meta.disabled = boolean(value)?;
    }
    if let Some(value) = find(map, "siteSpecific") {
        meta.site_specific = boolean(value)?;
    }
    if let Some(value) = find(map, "platform") {
        meta.platform = Some(strings(value)?);
    }
    if let Some(value) = find(map, "pageScripts") {
        meta.page_scripts = strings(value)?;
    }
    if let Some(value) = find(map, "agents") {
        meta.agents = Some(strings(value)?);
    }
    if let Some(value) = find(map, "settingsGate") {
        let gate = string(value)?;
        meta.settings_gate = (!gate.is_empty()).then_some(gate);
    }
    if let Some(value) = find(map, "metadata") {
        let Value::Map(inner) = value else {
            return None;
        };
        if let Some(internal) = find(inner, "internal") {
            meta.internal = boolean(internal)?;
        }
    }
    if let Some(value) = find(map, "autoInject") {
        let Value::Map(inner) = value else {
            return None;
        };
        if let Some(keywords) = find(inner, "keywords") {
            meta.keywords = strings(keywords)?;
        }
        if let Some(urls) = find(inner, "url") {
            meta.urls = strings(urls)?;
        }
    }
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(yaml: &str) -> String {
        format!("---\n{yaml}\n---\nBody line\n")
    }

    #[test]
    fn reads_every_field() {
        let text = md("name: \"Weekly review\"\n\
             description: 'It''s a review'\n\
             icon: \"https://example.com/i.png\"\n\
             disabled: true\n\
             platform: [windows, mac]\n\
             siteSpecific: true\n\
             agents:\n  - aside\n  - aside-code\n\
             settingsGate: experimental.computerUse\n\
             metadata:\n  internal: true\n  author: me\n\
             autoInject:\n  keywords: [\"weekly, review\", report]\n  url:\n    - github.com/*/issues\n    - example.com\n\
             license: MIT # a comment\n");
        let parsed = parse_skill_md(&text).unwrap();
        let m = parsed.meta;
        assert_eq!(m.name, "Weekly review");
        assert_eq!(m.description, "It's a review");
        assert_eq!(m.icon.as_deref(), Some("https://example.com/i.png"));
        assert!(m.disabled && m.site_specific && m.internal);
        assert_eq!(m.platform.unwrap(), ["windows", "mac"]);
        assert_eq!(m.agents.unwrap(), ["aside", "aside-code"]);
        assert_eq!(m.settings_gate.as_deref(), Some("experimental.computerUse"));
        assert_eq!(m.keywords, ["weekly, review", "report"]);
        assert_eq!(m.urls, ["github.com/*/issues", "example.com"]);
        assert_eq!(parsed.body, "Body line\n");
    }

    #[test]
    fn defaults_and_crlf_and_bom() {
        let text = "\u{feff}---\r\ndescription: Plain text here\r\n---\r\nBody\r\n";
        let parsed = parse_skill_md(text).unwrap();
        assert_eq!(parsed.meta.name, "");
        assert_eq!(parsed.meta.description, "Plain text here");
        assert!(!parsed.meta.disabled && parsed.meta.platform.is_none());
        assert_eq!(parsed.body, "Body\r\n");
    }

    #[test]
    fn second_try_quotes_unquoted_values() {
        // A colon followed by a space and a quote inside the value.
        let text =
            md("name: Notes: daily\ndescription: Use it when: the user says \"go\" or 'stop'");
        let m = parse_skill_md(&text).unwrap().meta;
        assert_eq!(m.name, "Notes: daily");
        assert_eq!(m.description, "Use it when: the user says \"go\" or 'stop'");
        // The second try rescues these three fields only.
        assert_eq!(
            parse_skill_md(&md("description: {a: b}"))
                .unwrap()
                .meta
                .description,
            "{a: b}"
        );
        assert!(parse_skill_md(&md("description: ok\nplatform: a: b")).is_none());
    }

    #[test]
    fn failures() {
        assert!(parse_skill_md("no frontmatter").is_none());
        assert!(
            parse_skill_md("---\ndescription: x\n").is_none(),
            "not closed"
        );
        assert!(parse_skill_md(&md("name: x")).is_none(), "no description");
        for bad in [
            "description: x\nlicense: |\n  block",
            "description: x\nlicense: {a: b}",
            "description: x\ndescription: y",
            "description: x\ndisabled: yes",
            "description: x\ndisabled: \"true\"",
            "description: x\nmetadata:\n  deep:\n    more: 1",
            "description: x\nautoInject: text",
            "description: x\n\tname: y",
            "description: \"open",
            "description: x\nlicense: &anchor y",
        ] {
            assert!(parse_skill_md(&md(bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn split_finds_the_block() {
        let text = "---\nname: x\n---\nbody\n";
        let parts = split(text).unwrap();
        assert_eq!(parts.yaml, "name: x\n");
        assert_eq!(parts.body, "body\n");
        assert_eq!(&text[parts.yaml_range.0..parts.yaml_range.1], parts.yaml);
    }
}
