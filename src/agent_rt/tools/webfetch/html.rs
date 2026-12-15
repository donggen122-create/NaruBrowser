//! HTML to Markdown for `webfetch` (docs/CEF_R12_TOOLS.md, 2.2): a tolerant
//! converter of our own, with no parser crate.
//!
//! The input is somebody's page, so every step is bounded:
//!
//! - the lexer only moves forward and every token consumes at least one byte,
//!   so no input makes it loop; a tag or a comment that never ends is the end
//!   of the page, as it is in a browser;
//! - the tree has at most [`MAX_NODES`] nodes and [`MAX_DEPTH`] open
//!   elements; the closing of an element that is not open costs one lookup;
//! - lists and quotes nest their prefixes only [`MAX_NEST`] levels deep, and
//!   the Markdown is cut at [`MAX_MARKDOWN_BYTES`].
//!
//! Text is decoded where it is read, so the tree holds finished text.

use std::borrow::Cow;
use std::cell::Cell;
use url::Url;

/// Elements the tree holds.
const MAX_NODES: usize = 400_000;
/// Open elements.
const MAX_DEPTH: usize = 200;
/// Levels of lists and quotes that get their own prefix.
const MAX_NEST: usize = 8;
/// What the Markdown of a page may be.
pub const MAX_MARKDOWN_BYTES: usize = 3 * 1024 * 1024;
/// How far up the stack an implied end tag looks for its element.
const IMPLIED_SCAN: usize = 24;
const MAX_TITLE_CHARS: usize = 300;
/// Longest table the Markdown shows as a table.
const MAX_TABLE_ROWS: usize = 1_000;
const MAX_TABLE_COLUMNS: usize = 40;

pub struct Converted {
    /// The text of the first `<title>`, cleaned.
    pub title: Option<String>,
    pub markdown: String,
    /// The Markdown was cut at [`MAX_MARKDOWN_BYTES`].
    pub cut: bool,
}

/// The page as Markdown. Relative addresses are made absolute against
/// `base`; `include_images` keeps `<img>` as `![alt](address)`.
pub fn to_markdown(html: &str, base: &Url, include_images: bool) -> Converted {
    let doc = build(html);
    let renderer = Renderer {
        nodes: &doc.nodes,
        base,
        images: include_images,
        used: Cell::new(0),
    };
    let blocks = renderer.blocks(&renderer.children(0), 0);
    Converted {
        title: doc.title,
        markdown: blocks.join("\n\n"),
        cut: renderer.over(),
    }
}

// ---------------------------------------------------------------- entities

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "copy" | "COPY" => "©",
        "reg" | "REG" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "lsquo" => "‘",
        "rsquo" => "’",
        "sbquo" => "‚",
        "ldquo" => "“",
        "rdquo" => "”",
        "bdquo" => "„",
        "laquo" => "«",
        "raquo" => "»",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "bull" => "•",
        "middot" => "·",
        "times" => "×",
        "divide" => "÷",
        "deg" => "°",
        "plusmn" => "±",
        "minus" => "−",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "sect" => "§",
        "para" => "¶",
        "dagger" => "†",
        "Dagger" => "‡",
        "permil" => "‰",
        "prime" => "′",
        "Prime" => "″",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "harr" => "↔",
        "lArr" => "⇐",
        "rArr" => "⇒",
        "hArr" => "⇔",
        "infin" => "∞",
        "ne" => "≠",
        "le" => "≤",
        "ge" => "≥",
        "asymp" => "≈",
        "sum" => "∑",
        "radic" => "√",
        "micro" => "µ",
        "frac12" => "½",
        "frac14" => "¼",
        "frac34" => "¾",
        "sup1" => "¹",
        "sup2" => "²",
        "sup3" => "³",
        "ordf" => "ª",
        "ordm" => "º",
        "iexcl" => "¡",
        "iquest" => "¿",
        "shy" | "zwj" | "zwnj" => "",
        "ensp" | "emsp" | "thinsp" => " ",
        "Agrave" => "À",
        "Aacute" => "Á",
        "Acirc" => "Â",
        "Atilde" => "Ã",
        "Auml" => "Ä",
        "Aring" => "Å",
        "AElig" => "Æ",
        "Ccedil" => "Ç",
        "Egrave" => "È",
        "Eacute" => "É",
        "Ecirc" => "Ê",
        "Euml" => "Ë",
        "Igrave" => "Ì",
        "Iacute" => "Í",
        "Icirc" => "Î",
        "Iuml" => "Ï",
        "Ntilde" => "Ñ",
        "Ograve" => "Ò",
        "Oacute" => "Ó",
        "Ocirc" => "Ô",
        "Otilde" => "Õ",
        "Ouml" => "Ö",
        "Oslash" => "Ø",
        "Ugrave" => "Ù",
        "Uacute" => "Ú",
        "Ucirc" => "Û",
        "Uuml" => "Ü",
        "Yacute" => "Ý",
        "szlig" => "ß",
        "agrave" => "à",
        "aacute" => "á",
        "acirc" => "â",
        "atilde" => "ã",
        "auml" => "ä",
        "aring" => "å",
        "aelig" => "æ",
        "ccedil" => "ç",
        "egrave" => "è",
        "eacute" => "é",
        "ecirc" => "ê",
        "euml" => "ë",
        "igrave" => "ì",
        "iacute" => "í",
        "icirc" => "î",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "ograve" => "ò",
        "oacute" => "ó",
        "ocirc" => "ô",
        "otilde" => "õ",
        "ouml" => "ö",
        "oslash" => "ø",
        "ugrave" => "ù",
        "uacute" => "ú",
        "ucirc" => "û",
        "uuml" => "ü",
        "yacute" => "ý",
        "yuml" => "ÿ",
        _ => return None,
    })
}

/// A character reference after `&`: the text it stands for and how many
/// bytes of `rest` it took. `legacy` allows the few names a page may write
/// without `;`, which is only done in text.
fn reference(rest: &str, legacy: bool) -> Option<(Cow<'static, str>, usize)> {
    let bytes = rest.as_bytes();
    if bytes.first() == Some(&b'#') {
        let (digits, radix, start) = match bytes.get(1) {
            Some(b'x') | Some(b'X') => (&bytes[2..], 16, 2),
            _ => (&bytes[1..], 10, 1),
        };
        let count = digits
            .iter()
            .take(8)
            .take_while(|b| (**b as char).is_digit(radix))
            .count();
        if count == 0 {
            return None;
        }
        let number = u32::from_str_radix(&rest[start..start + count], radix).unwrap_or(0xfffd);
        let ch = match number {
            0 | 0xd800..=0xdfff => '\u{fffd}',
            n => char::from_u32(n).unwrap_or('\u{fffd}'),
        };
        let used = start + count + usize::from(bytes.get(start + count) == Some(&b';'));
        return Some((Cow::Owned(ch.to_string()), used));
    }
    // A name is letters and digits, 32 at most.
    let length = bytes
        .iter()
        .take(32)
        .take_while(|b| b.is_ascii_alphanumeric())
        .count();
    if length == 0 {
        return None;
    }
    let name = &rest[..length];
    if bytes.get(length) == Some(&b';') {
        return named_entity(name).map(|text| (Cow::Borrowed(text), length + 1));
    }
    if legacy && matches!(name, "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg") {
        return named_entity(name).map(|text| (Cow::Borrowed(text), length));
    }
    None
}

/// The text with its character references decoded.
fn decode_entities(text: &str, legacy: bool) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        match reference(rest, legacy) {
            Some((decoded, used)) => {
                out.push_str(&decoded);
                rest = &rest[used..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

// ---------------------------------------------------------------- lexer

enum Token<'a> {
    Text(&'a str),
    Start {
        name: &'a str,
        /// What stands between the name and the `>`.
        attrs: &'a str,
        self_closing: bool,
    },
    End(&'a str),
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| from + at)
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    /// After the next `>`, or the end.
    fn skip_past_gt(&mut self, from: usize) {
        self.pos = self.src.as_bytes()[from..]
            .iter()
            .position(|&b| b == b'>')
            .map_or(self.src.len(), |at| from + at + 1);
    }

    fn next(&mut self) -> Option<Token<'a>> {
        let bytes = self.src.as_bytes();
        loop {
            if self.pos >= bytes.len() {
                return None;
            }
            if bytes[self.pos] != b'<' {
                let end = bytes[self.pos..]
                    .iter()
                    .position(|&b| b == b'<')
                    .map_or(bytes.len(), |at| self.pos + at);
                let text = &self.src[self.pos..end];
                self.pos = end;
                return Some(Token::Text(text));
            }
            let at = self.pos;
            let Some(&next) = bytes.get(at + 1) else {
                self.pos = bytes.len();
                return Some(Token::Text("<"));
            };
            match next {
                b'!' => {
                    if bytes[at + 2..].starts_with(b"--") {
                        // `<!-->` and `<!--->` are empty comments.
                        let from = at + 4;
                        if bytes.get(at + 4) == Some(&b'>') {
                            self.pos = at + 5;
                        } else if bytes[at + 2..].starts_with(b"---")
                            && bytes.get(at + 5) == Some(&b'>')
                        {
                            self.pos = at + 6;
                        } else {
                            self.pos = find_bytes(bytes, b"-->", from.min(bytes.len()))
                                .map_or(bytes.len(), |end| end + 3);
                        }
                        continue;
                    }
                    if bytes[at + 2..]
                        .get(..7)
                        .is_some_and(|head| head.eq_ignore_ascii_case(b"[cdata["))
                    {
                        let from = at + 9;
                        let end = find_bytes(bytes, b"]]>", from).unwrap_or(bytes.len());
                        self.pos = (end + 3).min(bytes.len());
                        return Some(Token::Text(&self.src[from..end]));
                    }
                    self.skip_past_gt(at + 2);
                }
                b'?' => self.skip_past_gt(at + 2),
                b'/' => match bytes.get(at + 2) {
                    Some(c) if c.is_ascii_alphabetic() => {
                        let end = bytes[at + 2..]
                            .iter()
                            .position(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
                            .map_or(bytes.len(), |p| at + 2 + p);
                        let name = &self.src[at + 2..end];
                        self.skip_past_gt(end);
                        return Some(Token::End(name));
                    }
                    Some(b'>') => self.pos = at + 3,
                    Some(_) => self.skip_past_gt(at + 2),
                    None => self.pos = bytes.len(),
                },
                c if c.is_ascii_alphabetic() => {
                    let name_end = bytes[at + 1..]
                        .iter()
                        .position(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
                        .map_or(bytes.len(), |p| at + 1 + p);
                    // The end of the tag: a `>` that is not in the quotes of
                    // a value.
                    let mut i = name_end;
                    let mut last = 0u8;
                    let end = loop {
                        let Some(&b) = bytes.get(i) else {
                            break None;
                        };
                        if b == b'>' {
                            break Some(i);
                        }
                        if (b == b'"' || b == b'\'') && last == b'=' {
                            match bytes[i + 1..].iter().position(|&q| q == b) {
                                Some(close) => {
                                    i += close + 2;
                                    last = b;
                                    continue;
                                }
                                None => break None,
                            }
                        }
                        if !b.is_ascii_whitespace() {
                            last = b;
                        }
                        i += 1;
                    };
                    let Some(end) = end else {
                        // The page ends inside the tag: the tag is dropped.
                        self.pos = bytes.len();
                        return None;
                    };
                    let name = &self.src[at + 1..name_end];
                    let attrs = &self.src[name_end..end];
                    self.pos = end + 1;
                    return Some(Token::Start {
                        name,
                        attrs,
                        self_closing: attrs.trim_end().ends_with('/'),
                    });
                }
                _ => {
                    self.pos = at + 1;
                    return Some(Token::Text("<"));
                }
            }
        }
    }

    /// The text up to the end tag of `name` (which is consumed too), for an
    /// element whose content is not markup. Without that end tag it is all
    /// that is left.
    fn raw_until(&mut self, name: &str) -> &'a str {
        let bytes = self.src.as_bytes();
        let start = self.pos;
        let mut i = start;
        while let Some(at) = bytes[i..].iter().position(|&b| b == b'<') {
            let lt = i + at;
            let after = lt + 2 + name.len();
            if bytes.get(lt + 1) == Some(&b'/')
                && bytes
                    .get(lt + 2..after)
                    .is_some_and(|word| word.eq_ignore_ascii_case(name.as_bytes()))
                && bytes
                    .get(after)
                    .is_none_or(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
            {
                self.skip_past_gt(after);
                return &self.src[start..lt];
            }
            i = lt + 1;
        }
        self.pos = bytes.len();
        &self.src[start..]
    }
}

/// The value of an attribute among the text of a tag, decoded.
fn attr(attrs: &str, wanted: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    loop {
        while bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/')
        {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let name_start = i;
        while bytes
            .get(i)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'=' && *b != b'/')
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        let mut value = "";
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
                i += 1;
            }
            match bytes.get(i) {
                Some(&quote) if quote == b'"' || quote == b'\'' => {
                    let from = i + 1;
                    let to = bytes[from..]
                        .iter()
                        .position(|&b| b == quote)
                        .map_or(bytes.len(), |at| from + at);
                    value = &attrs[from..to];
                    i = (to + 1).min(bytes.len());
                }
                Some(_) => {
                    let from = i;
                    while bytes.get(i).is_some_and(|b| !b.is_ascii_whitespace()) {
                        i += 1;
                    }
                    value = &attrs[from..i];
                }
                None => {}
            }
        }
        if name.eq_ignore_ascii_case(wanted) {
            return Some(decode_entities(value, false).into_owned());
        }
        if name.is_empty() {
            // Not a name at all (a stray `=`): step over it.
            i += 1;
        }
    }
}

// ---------------------------------------------------------------- tree

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Tag {
    Text,
    Root,
    A,
    Strong,
    Em,
    Del,
    Code,
    Br,
    Img,
    Heading,
    P,
    Block,
    Custom,
    Ul,
    Ol,
    Li,
    Dt,
    Dd,
    Blockquote,
    Pre,
    Hr,
    Table,
    TSection,
    Tr,
    Td,
    Caption,
    /// Any other element that has text of its own: its text is shown.
    Inline,
    // Elements that are not put in the tree.
    Void,
    Head,
    Title,
    /// Content is not markup, and not shown.
    Raw,
    /// Content is markup, and not shown.
    SkipTree,
}

const TAG_SLOTS: usize = 40;

impl Tag {
    fn of(name: &str) -> Tag {
        if name.len() > 12 {
            return if name.contains('-') {
                Tag::Custom
            } else {
                Tag::Inline
            };
        }
        let mut buf = [0u8; 12];
        let lower = &mut buf[..name.len()];
        lower.copy_from_slice(name.as_bytes());
        lower.make_ascii_lowercase();
        let Ok(lower) = std::str::from_utf8(lower) else {
            return Tag::Inline;
        };
        match lower {
            "a" => Tag::A,
            "b" | "strong" => Tag::Strong,
            "i" | "em" | "cite" => Tag::Em,
            "s" | "strike" | "del" => Tag::Del,
            "code" | "kbd" | "samp" | "tt" => Tag::Code,
            "br" => Tag::Br,
            "img" => Tag::Img,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Tag::Heading,
            "p" => Tag::P,
            "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside"
            | "address" | "figure" | "figcaption" | "form" | "fieldset" | "details" | "summary"
            | "dl" | "center" | "body" | "html" | "hgroup" | "legend" => Tag::Block,
            "dt" => Tag::Dt,
            "dd" => Tag::Dd,
            "ul" | "menu" | "dir" => Tag::Ul,
            "ol" => Tag::Ol,
            "li" => Tag::Li,
            "blockquote" => Tag::Blockquote,
            "pre" | "listing" => Tag::Pre,
            "hr" => Tag::Hr,
            "table" => Tag::Table,
            "thead" | "tbody" | "tfoot" => Tag::TSection,
            "tr" => Tag::Tr,
            "td" | "th" => Tag::Td,
            "caption" => Tag::Caption,
            "area" | "base" | "col" | "embed" | "input" | "link" | "meta" | "param" | "source"
            | "track" | "wbr" | "colgroup" => Tag::Void,
            "head" => Tag::Head,
            "title" => Tag::Title,
            "script" | "style" | "textarea" | "noscript" | "iframe" | "noembed" | "noframes" => {
                Tag::Raw
            }
            "template" | "svg" | "select" | "math" => Tag::SkipTree,
            _ if lower.contains('-') => Tag::Custom,
            _ => Tag::Inline,
        }
    }

    fn is_block(self) -> bool {
        matches!(
            self,
            Tag::Heading
                | Tag::P
                | Tag::Block
                | Tag::Custom
                | Tag::Ul
                | Tag::Ol
                | Tag::Li
                | Tag::Dt
                | Tag::Dd
                | Tag::Blockquote
                | Tag::Pre
                | Tag::Hr
                | Tag::Table
                | Tag::TSection
                | Tag::Tr
                | Tag::Td
                | Tag::Caption
        )
    }

    /// An inline element that can have other elements in it.
    fn is_inline_container(self) -> bool {
        matches!(
            self,
            Tag::A | Tag::Strong | Tag::Em | Tag::Del | Tag::Code | Tag::Inline
        )
    }

    /// Whether a start tag of this kind ends an open `<p>`.
    fn closes_p(self) -> bool {
        matches!(
            self,
            Tag::P
                | Tag::Block
                | Tag::Heading
                | Tag::Ul
                | Tag::Ol
                | Tag::Li
                | Tag::Dt
                | Tag::Dd
                | Tag::Blockquote
                | Tag::Pre
                | Tag::Hr
                | Tag::Table
        )
    }

    /// An element that has no children, so it is not left open.
    fn is_leaf(self) -> bool {
        matches!(self, Tag::Br | Tag::Img | Tag::Hr)
    }
}

const HAS_BLOCK: u8 = 1;
const COMPLEX: u8 = 2;
const NONE: u32 = u32::MAX;

struct Node {
    tag: Tag,
    /// `HAS_BLOCK`: an inline element with a block in it. `COMPLEX`: a table
    /// with a list, a quote, a heading, a code block or a table in it.
    flags: u8,
    /// A heading's level; 1 for a `<th>`.
    aux: u8,
    /// Text of a text node; the address of a link or an image; the start of
    /// a list; the `class` of code.
    data: String,
    first: u32,
    last: u32,
    next: u32,
}

impl Node {
    fn new(tag: Tag) -> Self {
        Self {
            tag,
            flags: 0,
            aux: 0,
            data: String::new(),
            first: NONE,
            last: NONE,
            next: NONE,
        }
    }
}

struct Doc {
    nodes: Vec<Node>,
    title: Option<String>,
}

struct Builder {
    nodes: Vec<Node>,
    /// Ids of the open elements; the root is always the first.
    stack: Vec<u32>,
    /// How many elements of each kind are open.
    open: [u32; TAG_SLOTS],
    tables: Vec<u32>,
    title: Option<String>,
    in_head: bool,
    skip: Option<(Tag, u32)>,
}

fn collapse(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for word in text.split(|c: char| c.is_whitespace() || c == '\u{a0}') {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= max_chars {
            return out.chars().take(max_chars).collect();
        }
    }
    out
}

fn build(html: &str) -> Doc {
    let mut builder = Builder {
        nodes: vec![Node::new(Tag::Root)],
        stack: vec![0],
        open: [0; TAG_SLOTS],
        tables: Vec::new(),
        title: None,
        in_head: false,
        skip: None,
    };
    let mut lexer = Lexer::new(html);
    while let Some(token) = lexer.next() {
        if builder.nodes.len() >= MAX_NODES {
            break;
        }
        if let Some((tag, depth)) = builder.skip {
            match token {
                Token::Start {
                    name, self_closing, ..
                } if Tag::of(name) == tag && !self_closing => {
                    builder.skip = Some((tag, depth + 1));
                }
                Token::End(name) if Tag::of(name) == tag => {
                    builder.skip = (depth > 1).then_some((tag, depth - 1));
                }
                _ => {}
            }
            continue;
        }
        match token {
            Token::Text(text) => builder.text(text),
            Token::Start {
                name,
                attrs,
                self_closing,
            } => builder.start(name, attrs, self_closing, &mut lexer),
            Token::End(name) => builder.end(Tag::of(name)),
        }
    }
    Doc {
        nodes: builder.nodes,
        title: builder.title,
    }
}

impl Builder {
    fn top(&self) -> u32 {
        self.stack[self.stack.len() - 1]
    }

    fn append(&mut self, parent: u32, node: Node) -> u32 {
        let id = self.nodes.len() as u32;
        let last = self.nodes[parent as usize].last;
        if last == NONE {
            self.nodes[parent as usize].first = id;
        } else {
            self.nodes[last as usize].next = id;
        }
        self.nodes[parent as usize].last = id;
        self.nodes.push(node);
        id
    }

    fn text(&mut self, text: &str) {
        if self.in_head {
            if text.trim().is_empty() {
                return;
            }
            self.in_head = false;
        }
        let decoded = decode_entities(text, true);
        let parent = self.top();
        let last = self.nodes[parent as usize].last;
        if last != NONE && self.nodes[last as usize].tag == Tag::Text {
            self.nodes[last as usize].data.push_str(&decoded);
        } else {
            let mut node = Node::new(Tag::Text);
            node.data = decoded.into_owned();
            self.append(parent, node);
        }
    }

    /// Closes everything above `len` open elements.
    fn pop_to(&mut self, len: usize) {
        while self.stack.len() > len.max(1) {
            let id = self.stack.pop().unwrap_or(0);
            let tag = self.nodes[id as usize].tag;
            self.open[tag as usize] = self.open[tag as usize].saturating_sub(1);
            if tag == Tag::Table {
                self.tables.pop();
            }
        }
    }

    /// Closes the nearest open element of one of `targets` (and what is in
    /// it), unless an element of `stops` comes first.
    fn close_nearest(&mut self, targets: &[Tag], stops: &[Tag]) {
        let low = self.stack.len().saturating_sub(IMPLIED_SCAN).max(1);
        for index in (low..self.stack.len()).rev() {
            let tag = self.nodes[self.stack[index] as usize].tag;
            if targets.contains(&tag) {
                self.pop_to(index);
                return;
            }
            if stops.contains(&tag) {
                return;
            }
        }
    }

    fn start(&mut self, name: &str, attrs: &str, self_closing: bool, lexer: &mut Lexer<'_>) {
        let tag = Tag::of(name);
        match tag {
            Tag::Void => return,
            Tag::Head => {
                self.in_head = true;
                return;
            }
            Tag::Title => {
                if !self_closing {
                    let raw = lexer.raw_until("title");
                    if self.title.is_none() {
                        let title = collapse(&decode_entities(raw, true), MAX_TITLE_CHARS);
                        if !title.is_empty() {
                            self.title = Some(title);
                        }
                    }
                }
                return;
            }
            Tag::Raw => {
                if !self_closing {
                    lexer.raw_until(&name.to_ascii_lowercase());
                }
                return;
            }
            Tag::SkipTree => {
                if !self_closing {
                    self.skip = Some((tag, 1));
                }
                return;
            }
            _ => {}
        }
        // Anything that is not the head's own ends the head.
        self.in_head = false;
        if tag.closes_p() && self.open[Tag::P as usize] > 0 {
            self.close_nearest(&[Tag::P], &[Tag::Td, Tag::Table]);
        }
        match tag {
            Tag::Li => self.close_nearest(&[Tag::Li], &[Tag::Ul, Tag::Ol]),
            Tag::Dt | Tag::Dd => {
                self.close_nearest(&[Tag::Dt, Tag::Dd], &[Tag::Ul, Tag::Ol, Tag::Table])
            }
            Tag::Tr => self.close_nearest(&[Tag::Tr], &[Tag::Table]),
            Tag::Td => self.close_nearest(&[Tag::Td], &[Tag::Tr, Tag::Table]),
            Tag::TSection => {
                self.close_nearest(&[Tag::TSection], &[Tag::Table]);
                self.close_nearest(&[Tag::Tr], &[Tag::Table]);
            }
            Tag::Heading => {
                let top = self.top();
                if self.nodes[top as usize].tag == Tag::Heading {
                    self.pop_to(self.stack.len() - 1);
                }
            }
            _ => {}
        }

        let mut node = Node::new(tag);
        match tag {
            Tag::A => node.data = attr(attrs, "href").unwrap_or_default(),
            Tag::Img => node.data = attr(attrs, "src").unwrap_or_default(),
            Tag::Ol => node.data = attr(attrs, "start").unwrap_or_default(),
            Tag::Code | Tag::Pre => node.data = attr(attrs, "class").unwrap_or_default(),
            Tag::Heading => {
                node.aux = name
                    .as_bytes()
                    .get(1)
                    .filter(|b| (b'1'..=b'6').contains(*b))
                    .map_or(2, |b| b - b'0');
            }
            Tag::Td => node.aux = u8::from(name.eq_ignore_ascii_case("th")),
            _ => {}
        }

        if tag.is_block() {
            // The inline elements around a block are not inline any more.
            for index in (0..self.stack.len()).rev() {
                let ancestor = &mut self.nodes[self.stack[index] as usize];
                if !ancestor.tag.is_inline_container() || ancestor.flags & HAS_BLOCK != 0 {
                    break;
                }
                ancestor.flags |= HAS_BLOCK;
            }
        }
        if matches!(
            tag,
            Tag::Table | Tag::Ul | Tag::Ol | Tag::Pre | Tag::Blockquote | Tag::Heading | Tag::Hr
        ) {
            if let Some(&table) = self.tables.last() {
                self.nodes[table as usize].flags |= COMPLEX;
            }
        }

        let parent = self.top();
        let id = self.append(parent, node);
        if tag == Tag::Img {
            if let Some(alt) = attr(attrs, "alt").filter(|alt| !alt.is_empty()) {
                let mut text = Node::new(Tag::Text);
                text.data = alt;
                self.append(id, text);
            }
        }
        if !self_closing && !tag.is_leaf() && self.stack.len() < MAX_DEPTH {
            self.stack.push(id);
            self.open[tag as usize] += 1;
            if tag == Tag::Table {
                self.tables.push(id);
            }
        }
    }

    fn end(&mut self, tag: Tag) {
        match tag {
            Tag::Head => {
                self.in_head = false;
                return;
            }
            Tag::Text | Tag::Root | Tag::Void | Tag::Title | Tag::Raw | Tag::SkipTree => return,
            _ => {}
        }
        // Past the limit nothing is closed, because what was opened there
        // was not left open.
        if self.open[tag as usize] == 0 || self.stack.len() >= MAX_DEPTH {
            return;
        }
        for index in (1..self.stack.len()).rev() {
            if self.nodes[self.stack[index] as usize].tag == tag {
                self.pop_to(index);
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- Markdown

/// A run of inline content.
#[derive(Default)]
struct Inline {
    buf: String,
    /// White space is waiting to be written before the next word.
    space: bool,
    /// The run began with white space.
    lead: bool,
}

impl Inline {
    fn put_space(&mut self) {
        if self.space && !self.buf.is_empty() && !self.buf.ends_with('\n') {
            self.buf.push(' ');
        }
        self.space = false;
    }

    fn gap(&mut self) {
        if self.buf.is_empty() {
            self.lead = true;
        }
        self.space = true;
    }

    fn text(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_whitespace() || c == '\u{a0}' {
                self.gap();
            } else {
                self.put_space();
                self.buf.push(c);
            }
        }
    }

    fn raw(&mut self, text: &str) {
        self.put_space();
        self.buf.push_str(text);
    }

    fn line_break(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let kept = self.buf.trim_end_matches(' ').len();
        self.buf.truncate(kept);
        self.buf.push_str("  \n");
        self.space = false;
    }

    fn finish(self) -> String {
        self.buf.trim().to_owned()
    }
}

#[derive(Clone, Copy, Default)]
struct Flags {
    link: bool,
    strong: bool,
    em: bool,
    del: bool,
    code: bool,
}

struct Renderer<'a> {
    nodes: &'a [Node],
    base: &'a Url,
    images: bool,
    /// What was written so far, in bytes; the cut is made when it passes
    /// [`MAX_MARKDOWN_BYTES`].
    used: Cell<usize>,
}

/// Makes a text a link destination: no space, no parenthesis, no angle
/// bracket.
fn destination(url: &Url) -> String {
    url.as_str()
        .replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E")
}

impl Renderer<'_> {
    fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    fn children(&self, id: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut next = self.node(id).first;
        while next != NONE {
            out.push(next);
            next = self.node(next).next;
        }
        out
    }

    fn spend(&self, bytes: usize) {
        self.used.set(self.used.get().saturating_add(bytes));
    }

    fn over(&self) -> bool {
        self.used.get() > MAX_MARKDOWN_BYTES
    }

    /// The address of a link, or `None` when only its text is kept: it is
    /// empty, only a place in the page, or not `http`, `https`, `mailto` or
    /// `tel` (which keeps `javascript:`, `data:` and `vbscript:` out).
    fn link_target(&self, href: &str) -> Option<String> {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return None;
        }
        let url = self.base.join(href).ok()?;
        matches!(url.scheme(), "http" | "https" | "mailto" | "tel").then(|| destination(&url))
    }

    fn image_target(&self, src: &str) -> Option<String> {
        if src.trim().is_empty() {
            return None;
        }
        let url = self.base.join(src.trim()).ok()?;
        matches!(url.scheme(), "http" | "https").then(|| destination(&url))
    }

    fn is_inline(&self, id: u32) -> bool {
        let node = self.node(id);
        match node.tag {
            Tag::Text | Tag::Br | Tag::Img | Tag::A => true,
            tag if tag.is_inline_container() => node.flags & HAS_BLOCK == 0,
            _ => false,
        }
    }

    /// The text of the children, as one line.
    fn flat(&self, id: u32) -> String {
        let mut run = Inline::default();
        for child in self.children(id) {
            self.inline(child, &mut run, Flags::default());
        }
        run.finish().replace("  \n", " ").replace('\n', " ")
    }

    /// The children rendered on their own, with the flags of the element
    /// they belong to. Returns the text and whether white space was at its
    /// two ends.
    fn captured(&self, id: u32, flags: Flags) -> (String, bool, bool) {
        let mut run = Inline::default();
        for child in self.children(id) {
            self.inline(child, &mut run, flags);
        }
        let lead = run.lead;
        let trail = run.space;
        (run.finish(), lead, trail)
    }

    fn inline(&self, id: u32, run: &mut Inline, flags: Flags) {
        if self.over() {
            return;
        }
        let node = self.node(id);
        match node.tag {
            Tag::Text => {
                self.spend(node.data.len());
                run.text(&node.data);
            }
            Tag::Br => run.line_break(),
            Tag::Img => {
                if !self.images {
                    return;
                }
                let alt = self
                    .children(id)
                    .first()
                    .map(|&alt| self.node(alt).data.clone())
                    .unwrap_or_default();
                if let Some(target) = self.image_target(&node.data) {
                    let alt = collapse(&alt, 300).replace(']', "\\]");
                    self.spend(alt.len() + target.len() + 5);
                    run.raw(&format!("![{alt}]({target})"));
                }
            }
            Tag::A if !flags.link => {
                let target = self.link_target(&node.data);
                let inner = Flags {
                    link: target.is_some(),
                    ..flags
                };
                let Some(target) = target else {
                    for child in self.children(id) {
                        self.inline(child, run, inner);
                    }
                    return;
                };
                let (text, lead, trail) = self.captured(id, inner);
                let text = text.replace("  \n", " ").replace('\n', " ");
                if lead {
                    run.gap();
                }
                if !text.is_empty() {
                    self.spend(text.len() + target.len() + 4);
                    run.raw(&format!("[{text}]({target})"));
                }
                if trail {
                    run.gap();
                }
            }
            Tag::Strong if !flags.strong => self.wrapped(
                id,
                run,
                Flags {
                    strong: true,
                    ..flags
                },
                "**",
            ),
            Tag::Em if !flags.em => self.wrapped(id, run, Flags { em: true, ..flags }, "*"),
            Tag::Del if !flags.del => self.wrapped(id, run, Flags { del: true, ..flags }, "~~"),
            Tag::Code if !flags.code => {
                let (text, lead, trail) = self.captured(
                    id,
                    Flags {
                        code: true,
                        ..flags
                    },
                );
                if lead {
                    run.gap();
                }
                if !text.is_empty() {
                    let text = text.replace("  \n", " ").replace('\n', " ");
                    let longest = longest_run(&text, '`');
                    let fence = "`".repeat(longest + 1);
                    let pad = if text.starts_with('`') || text.ends_with('`') {
                        " "
                    } else {
                        ""
                    };
                    self.spend(text.len() + 2 * fence.len());
                    run.raw(&format!("{fence}{pad}{text}{pad}{fence}"));
                }
                if trail {
                    run.gap();
                }
            }
            tag => {
                // Anything else is passed through; a block in the middle of
                // a line only separates what is before it from what follows.
                let separate = tag.is_block() || tag == Tag::Td;
                if separate {
                    run.gap();
                }
                for child in self.children(id) {
                    self.inline(child, run, flags);
                }
                if separate {
                    run.gap();
                }
            }
        }
    }

    fn wrapped(&self, id: u32, run: &mut Inline, flags: Flags, mark: &str) {
        let (text, lead, trail) = self.captured(id, flags);
        if lead {
            run.gap();
        }
        if !text.is_empty() {
            self.spend(text.len() + 2 * mark.len());
            run.raw(&format!("{mark}{text}{mark}"));
        }
        if trail {
            run.gap();
        }
    }

    /// The blocks of a list of siblings, each a Markdown text without blank
    /// lines at its ends. `depth` counts the lists and quotes around.
    fn blocks(&self, ids: &[u32], depth: usize) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut run = Inline::default();
        let flush = |run: &mut Inline, out: &mut Vec<String>| {
            let text = std::mem::take(run).finish();
            if !text.is_empty() {
                out.push(text);
            }
        };
        for &id in ids {
            if self.over() {
                break;
            }
            if self.is_inline(id) {
                self.inline(id, &mut run, Flags::default());
                continue;
            }
            flush(&mut run, &mut out);
            let node = self.node(id);
            match node.tag {
                Tag::Heading => {
                    let text = self.flat(id);
                    if !text.is_empty() {
                        self.spend(text.len() + 8);
                        out.push(format!(
                            "{} {text}",
                            "#".repeat(node.aux.clamp(1, 6) as usize)
                        ));
                    }
                }
                Tag::Hr => out.push("---".into()),
                Tag::Ul | Tag::Ol => out.extend(self.list(id, depth)),
                Tag::Blockquote => out.extend(self.quote(id, depth)),
                Tag::Pre => out.extend(self.pre(id)),
                Tag::Table => out.extend(self.table(id, depth)),
                _ => out.extend(self.blocks(&self.children(id), depth)),
            }
        }
        flush(&mut run, &mut out);
        out
    }

    fn list(&self, id: u32, depth: usize) -> Option<String> {
        let ordered = self.node(id).tag == Tag::Ol;
        let mut number: usize = self
            .node(id)
            .data
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n < 1_000_000)
            .unwrap_or(1);
        let mut items: Vec<String> = Vec::new();
        for child in self.children(id) {
            if self.over() {
                break;
            }
            let body = if self.node(child).tag == Tag::Li {
                self.blocks(&self.children(child), depth + 1).join("\n")
            } else if self.node(child).tag == Tag::Text && self.node(child).data.trim().is_empty() {
                continue;
            } else {
                self.blocks(&[child], depth + 1).join("\n")
            };
            if body.is_empty() {
                continue;
            }
            if depth >= MAX_NEST {
                items.push(body);
                continue;
            }
            let marker = if ordered {
                format!("{number}. ")
            } else {
                "- ".to_owned()
            };
            number += 1;
            let indent = " ".repeat(marker.len());
            let mut item = String::with_capacity(body.len() + marker.len());
            for (line_no, line) in body.split('\n').enumerate() {
                if line_no == 0 {
                    item.push_str(&marker);
                } else {
                    item.push('\n');
                    if !line.is_empty() {
                        item.push_str(&indent);
                    }
                }
                item.push_str(line);
            }
            items.push(item);
        }
        if items.is_empty() {
            return None;
        }
        Some(items.join(if depth >= MAX_NEST { "\n\n" } else { "\n" }))
    }

    fn quote(&self, id: u32, depth: usize) -> Option<String> {
        let inner = self.blocks(&self.children(id), depth + 1).join("\n\n");
        if inner.is_empty() {
            return None;
        }
        if depth >= MAX_NEST {
            return Some(inner);
        }
        let mut out = String::with_capacity(inner.len() + 16);
        for (line_no, line) in inner.split('\n').enumerate() {
            if line_no > 0 {
                out.push('\n');
            }
            if line.is_empty() {
                out.push('>');
            } else {
                out.push_str("> ");
                out.push_str(line);
            }
        }
        Some(out)
    }

    fn pre(&self, id: u32) -> Option<String> {
        let mut text = String::new();
        let mut language = self.language(id);
        let mut stack = vec![id];
        // The text in document order, without a recursion.
        let mut order: Vec<u32> = Vec::new();
        while let Some(current) = stack.pop() {
            order.push(current);
            let mut kids = self.children(current);
            kids.reverse();
            stack.extend(kids);
        }
        for current in order {
            let node = self.node(current);
            match node.tag {
                Tag::Text => text.push_str(&node.data),
                Tag::Br => text.push('\n'),
                Tag::Code if language.is_none() => language = self.language(current),
                _ => {}
            }
        }
        let text = text.strip_prefix('\n').unwrap_or(&text).trim_end();
        if text.trim().is_empty() {
            return None;
        }
        self.spend(text.len() + 8);
        let fence = "`".repeat(longest_run(text, '`').max(2) + 1);
        Some(format!(
            "{fence}{}\n{text}\n{fence}",
            language.unwrap_or_default()
        ))
    }

    fn language(&self, id: u32) -> Option<String> {
        self.node(id)
            .data
            .split_whitespace()
            .find_map(|class| {
                class
                    .strip_prefix("language-")
                    .or_else(|| class.strip_prefix("lang-"))
            })
            .filter(|name| {
                name.len() <= 30
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-_#.".contains(c))
            })
            .map(str::to_owned)
    }

    fn table(&self, id: u32, depth: usize) -> Vec<String> {
        let node = self.node(id);
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut caption = String::new();
        let mut simple = node.flags & COMPLEX == 0;
        if simple {
            let mut row_ids: Vec<u32> = Vec::new();
            for child in self.children(id) {
                match self.node(child).tag {
                    Tag::Tr => row_ids.push(child),
                    Tag::TSection => row_ids.extend(
                        self.children(child)
                            .into_iter()
                            .filter(|row| self.node(*row).tag == Tag::Tr),
                    ),
                    Tag::Caption => caption = self.flat(child),
                    _ => {}
                }
            }
            if row_ids.len() > MAX_TABLE_ROWS {
                simple = false;
            }
            for row in row_ids {
                let cells: Vec<String> = self
                    .children(row)
                    .into_iter()
                    .filter(|cell| self.node(*cell).tag == Tag::Td)
                    .map(|cell| self.flat(cell).replace('|', "\\|"))
                    .collect();
                if cells.len() > MAX_TABLE_COLUMNS {
                    simple = false;
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
        }
        if !simple || rows.is_empty() {
            // A layout, or a table with more in it than text: the cells
            // follow each other as blocks.
            return self.blocks(&self.children(id), depth);
        }
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        let line = |cells: &[String]| {
            let mut text = String::from("|");
            for column in 0..columns {
                text.push(' ');
                text.push_str(cells.get(column).map_or("", String::as_str));
                text.push_str(" |");
            }
            text
        };
        let mut table = line(&rows[0]);
        table.push('\n');
        table.push('|');
        table.push_str(&" --- |".repeat(columns));
        for row in &rows[1..] {
            table.push('\n');
            table.push_str(&line(row));
        }
        self.spend(table.len());
        let mut out = Vec::new();
        if !caption.is_empty() {
            out.push(caption);
        }
        out.push(table);
        out
    }
}

/// The longest run of `c` in a text.
fn longest_run(text: &str, c: char) -> usize {
    let mut longest = 0;
    let mut current = 0;
    for ch in text.chars() {
        if ch == c {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    longest
}

#[cfg(test)]
mod tests;
