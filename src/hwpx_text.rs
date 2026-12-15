//! The text of a Hancom Korean document (`.hwpx`) the user attaches to a
//! message of the new agent runtime. The document is turned into plain UTF-8
//! text here, before it is staged, and only that text is kept: the staged
//! file is an ordinary text attachment that `read_file` reads like any other.
//!
//! An HWPX file is a ZIP package. Three kinds of parts are opened: `mimetype`
//! (which must say `application/hwp+zip`), `Contents/content.hpf` (the OPF
//! manifest and spine) and the body sections the spine selects. A section is
//! selected only when the spine references a manifest item whose `href` is
//! exactly `Contents/section<N>.xml`; the sections are read in spine order,
//! whatever their numbers, and a section the spine does not list is never
//! read. `Contents/header.xml`, the preview text, the metadata, scripts and
//! binary data are never read.
//!
//! In a section the text of paragraphs (`hp:p`), runs (`hp:run`) and text
//! (`hp:t`, with its tabs, line breaks and fixed spaces) is taken, as is the
//! text of tables (cells on a row are separated by tabs) and of the text
//! boxes of drawing objects. Controls (headers, footers, footnotes, endnotes,
//! hidden comments, fields, memos), the section properties, tracked deletions
//! (`hp:deleteBegin`..`hp:deleteEnd`), pictures, OLE objects, equations and
//! elements of another vocabulary are left out. A DTD or an entity other than
//! the five XML ones refuses the file. The result is plain text.
//!
//! Every input is bounded: the archive, its number of entries and the length
//! of their names, the bytes actually decompressed of each part and of all
//! the parts together, the number of sections, the depth of the XML and the
//! length of the text. This module performs no file I/O.

use crate::office_package::{self, reader, tidy, Package, PackageError};
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use std::collections::{HashMap, HashSet};

/// Most bytes of a `.hwpx` (the bound of any staged upload).
pub const MAX_HWPX_BYTES: usize = crate::file_attach::MAX_STAGED_BYTES;
/// Most entries the package may list.
pub const MAX_ENTRIES: usize = office_package::MAX_ENTRIES;
/// Most bytes of one entry name.
pub const MAX_ENTRY_NAME_BYTES: usize = office_package::MAX_ENTRY_NAME_BYTES;
/// Most bytes `mimetype` may decompress to.
pub const MAX_MIMETYPE_BYTES: u64 = 64;
/// Most bytes `Contents/content.hpf` may decompress to.
pub const MAX_MANIFEST_BYTES: u64 = office_package::MAX_CONTENT_TYPES_BYTES;
/// Most bytes all the body sections together may decompress to.
pub const MAX_SECTION_BYTES: u64 = 64 * 1024 * 1024;
/// Most body sections the spine may select.
pub const MAX_SECTIONS: usize = 256;
/// Most elements open at once.
pub const MAX_XML_DEPTH: usize = office_package::MAX_XML_DEPTH;
/// Most characters of the text that is kept.
pub const MAX_TEXT_CHARS: usize = 1_000_000;
/// Most characters of the preview a chip shows.
pub const PREVIEW_CHARS: usize = 80;

pub const HWPX_TOO_LARGE: &str = "한글 문서는 32MB까지 첨부할 수 있습니다.";
pub const HWPX_DAMAGED: &str =
    "한글 문서(.hwpx)를 읽을 수 없습니다. 손상되었거나 표준 HWPX 문서가 아닙니다.";
pub const HWPX_CONTENT_TOO_LARGE: &str = "한글 문서의 본문이 너무 커서 첨부할 수 없습니다.";
pub const HWPX_TEXT_TOO_LONG: &str = "한글 문서의 글이 1,000,000자를 넘어 첨부할 수 없습니다.";
pub const HWPX_EMPTY: &str = "한글 문서에 읽을 수 있는 글이 없습니다.";

const MIMETYPE_PART: &str = "mimetype";
const MIMETYPE: &str = "application/hwp+zip";
const MANIFEST_PART: &str = "Contents/content.hpf";

/// Whether a cleaned file name ([`crate::file_attach::decode_name`]) is the
/// name of a `.hwpx`.
pub fn is_hwpx_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && extension.eq_ignore_ascii_case("hwpx"),
        None => false,
    }
}

/// The plain text of a `.hwpx`: paragraphs on lines of their own, the cells
/// of a table row separated by tabs. A refusal is a Korean sentence for the
/// chip.
pub fn extract_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_HWPX_BYTES {
        return Err(HWPX_TOO_LARGE.into());
    }
    let mut package = Package::open(
        bytes,
        MAX_MIMETYPE_BYTES + MAX_MANIFEST_BYTES + MAX_SECTION_BYTES,
    )
    .map_err(error)?;
    let mimetype = package
        .read(MIMETYPE_PART, MAX_MIMETYPE_BYTES)
        .map_err(damaged)?;
    if mimetype.trim() != MIMETYPE {
        return Err(HWPX_DAMAGED.into());
    }
    let manifest = package.read(MANIFEST_PART, MAX_MANIFEST_BYTES).map_err(error)?;
    let sections = selected_sections(&manifest)?;
    drop(manifest);
    let mut text = Text::default();
    for section in &sections {
        let xml = package.read(section, MAX_SECTION_BYTES).map_err(error)?;
        section_text(&xml, &mut text)?;
    }
    drop(package);
    let text = tidy(&text.out);
    if text.is_empty() {
        return Err(HWPX_EMPTY.into());
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(HWPX_TEXT_TOO_LONG.into());
    }
    Ok(text)
}

/// The first characters of a text on one line, as a chip shows them.
pub fn preview(text: &str) -> String {
    office_package::preview(text, PREVIEW_CHARS)
}

/// The sentence of a refusal of the package.
fn error(error: PackageError) -> String {
    match error {
        PackageError::Damaged => HWPX_DAMAGED,
        PackageError::TooLarge => HWPX_CONTENT_TOO_LARGE,
    }
    .into()
}

fn damaged(_: PackageError) -> String {
    HWPX_DAMAGED.into()
}

// ---------------------------------------------------------------------------
// The manifest and the spine
// ---------------------------------------------------------------------------

const NS_OPF: [&str; 2] = ["http://www.idpf.org/2007/opf/", "http://www.idpf.org/2007/opf"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Manifest,
    Spine,
}

/// The entry names of the body sections, in spine order. The manifest is
/// strict: an id or a spine entry named twice, a reference to nothing, a
/// manifest or spine that is missing or repeated, or an unsafe `href` of a
/// spine item is refused rather than guessed at.
fn selected_sections(xml: &str) -> Result<Vec<String>, String> {
    let mut reader = reader(xml);
    let mut depth = 0usize;
    let mut root = false;
    let mut seen = [false; 2];
    // The container (manifest or spine) that is open at level 2.
    let mut open: Option<Part> = None;
    // (id, href, media-type)
    let mut items: Vec<(String, String, Option<String>)> = Vec::new();
    let mut itemrefs: Vec<String> = Vec::new();
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|_| HWPX_DAMAGED)?;
        let ours = matches!(
            office_package::namespace(&resolved).map_err(damaged)?,
            Some(uri) if NS_OPF.contains(&uri)
        );
        let (element, level, empty) = match event {
            Event::DocType(_) => return Err(HWPX_DAMAGED.into()),
            Event::Start(element) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(HWPX_DAMAGED.into());
                }
                (element, depth, false)
            }
            Event::Empty(element) => {
                if depth == 0 || depth + 1 > MAX_XML_DEPTH {
                    return Err(HWPX_DAMAGED.into());
                }
                (element, depth + 1, true)
            }
            Event::End(_) => {
                if depth == 2 {
                    open = None;
                }
                depth = depth.checked_sub(1).ok_or(HWPX_DAMAGED)?;
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let local = element.local_name();
        let local: &str = local.as_ref();
        match level {
            1 => {
                // Exactly one root, and it is the OPF package.
                if root || !ours || local != "package" {
                    return Err(HWPX_DAMAGED.into());
                }
                root = true;
            }
            2 if ours => {
                let part = match local {
                    "manifest" => Part::Manifest,
                    "spine" => Part::Spine,
                    _ => continue,
                };
                let index = (part == Part::Spine) as usize;
                if std::mem::replace(&mut seen[index], true) {
                    return Err(HWPX_DAMAGED.into());
                }
                if !empty {
                    open = Some(part);
                }
            }
            3 if ours => match (open, local) {
                (Some(Part::Manifest), "item") => {
                    let attribute = |name| office_package::attribute(&element, name).map_err(damaged);
                    let id = attribute("id")?.ok_or(HWPX_DAMAGED)?;
                    let href = attribute("href")?.ok_or(HWPX_DAMAGED)?;
                    if id.is_empty() || href.is_empty() {
                        return Err(HWPX_DAMAGED.into());
                    }
                    items.push((id, href, attribute("media-type")?));
                }
                (Some(Part::Spine), "itemref") => {
                    let idref = office_package::attribute(&element, "idref")
                        .map_err(damaged)?
                        .ok_or(HWPX_DAMAGED)?;
                    if idref.is_empty() {
                        return Err(HWPX_DAMAGED.into());
                    }
                    itemrefs.push(idref);
                }
                _ => {}
            },
            _ => {}
        }
    }
    if !root || depth != 0 || !seen[0] || !seen[1] {
        return Err(HWPX_DAMAGED.into());
    }

    // Ids and targets are unique; a spine names an item once.
    let mut by_id: HashMap<&str, (&str, Option<&str>)> = HashMap::new();
    let mut hrefs: HashSet<&str> = HashSet::new();
    for (id, href, media) in &items {
        if by_id
            .insert(id.as_str(), (href.as_str(), media.as_deref()))
            .is_some()
            || !hrefs.insert(href.as_str())
        {
            return Err(HWPX_DAMAGED.into());
        }
    }
    let mut listed: HashSet<&str> = HashSet::new();
    let mut sections = Vec::new();
    for idref in &itemrefs {
        if !listed.insert(idref.as_str()) {
            return Err(HWPX_DAMAGED.into());
        }
        let &(href, media) = by_id.get(idref.as_str()).ok_or(HWPX_DAMAGED)?;
        if !safe_href(href) {
            return Err(HWPX_DAMAGED.into());
        }
        // The header, and anything else that is not a body section, is not
        // read.
        if !is_section_href(href) {
            continue;
        }
        if let Some(media) = media {
            let media = media.trim();
            if !media.eq_ignore_ascii_case("application/xml")
                && !media.eq_ignore_ascii_case("text/xml")
            {
                return Err(HWPX_DAMAGED.into());
            }
        }
        if sections.len() >= MAX_SECTIONS {
            return Err(HWPX_CONTENT_TOO_LARGE.into());
        }
        sections.push(href.to_owned());
    }
    if sections.is_empty() {
        return Err(HWPX_DAMAGED.into());
    }
    Ok(sections)
}

/// A relative path inside the package: no scheme, query, fragment, escape,
/// backslash, control character, absolute start or `.`/`..`/empty segment.
fn safe_href(href: &str) -> bool {
    !href.starts_with('/')
        && !href
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '\\' | '?' | '#' | '%'))
        && href
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// `Contents/section<digits>.xml`, exactly.
fn is_section_href(href: &str) -> bool {
    href.strip_prefix("Contents/section")
        .and_then(|rest| rest.strip_suffix(".xml"))
        .is_some_and(|digits| {
            !digits.is_empty() && digits.len() <= 9 && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

// ---------------------------------------------------------------------------
// A section
// ---------------------------------------------------------------------------

const NS_PARAGRAPH: [&str; 2] = [
    "http://www.hancom.co.kr/hwpml/2011/paragraph",
    "http://www.owpml.org/owpml/2024/paragraph",
];
const NS_SECTION: [&str; 2] = [
    "http://www.hancom.co.kr/hwpml/2011/section",
    "http://www.owpml.org/owpml/2024/section",
];

/// The vocabulary an element belongs to, by its namespace and not by the
/// prefix a producer chose.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    Paragraph,
    Section,
    Other,
}

fn classify(resolved: &ResolveResult<'_>) -> Result<Ns, String> {
    Ok(match office_package::namespace(resolved).map_err(damaged)? {
        Some(uri) if NS_PARAGRAPH.contains(&uri) => Ns::Paragraph,
        Some(uri) if NS_SECTION.contains(&uri) => Ns::Section,
        _ => Ns::Other,
    })
}

/// Elements of the paragraph vocabulary whose whole content is left out:
/// section properties, controls (headers, footers, notes, hidden comments,
/// fields and memos live in them), and drawn objects that hold no body text.
fn skipped(name: &str) -> bool {
    matches!(
        name,
        "secPr"
            | "ctrl"
            | "fieldBegin"
            | "header"
            | "footer"
            | "footNote"
            | "endNote"
            | "hiddenComment"
            | "pic"
            | "ole"
            | "equation"
            | "video"
            | "chart"
            | "shapeComment"
    )
}

#[derive(Default)]
struct Text {
    out: String,
    /// Open `hp:tc`.
    cells: usize,
    /// Open `hp:t`.
    texts: usize,
    /// Open `hp:run`.
    runs: usize,
    /// Between `hp:deleteBegin` and `hp:deleteEnd`.
    deleted: bool,
}

impl Text {
    fn push(&mut self, text: &str) -> Result<(), String> {
        if self.texts == 0 || self.deleted {
            return Ok(());
        }
        self.out.push_str(text);
        // A bound of the memory; the exact count is taken at the end.
        if self.out.len() > MAX_TEXT_CHARS * 4 {
            return Err(HWPX_TEXT_TOO_LONG.into());
        }
        Ok(())
    }

    fn push_char(&mut self, c: char) {
        if (self.texts > 0 || self.runs > 0) && !self.deleted {
            self.out.push(c);
        }
    }

    /// An element that starts (`empty`: and ends at once).
    fn open(&mut self, name: &str, empty: bool) {
        match name {
            "t" => self.texts += 1,
            "run" => self.runs += 1,
            "tc" => self.cells += 1,
            "tab" => self.push_char('\t'),
            "lineBreak" => self.push_char('\n'),
            "nbSpace" | "fwSpace" => self.push_char(' '),
            "hyphen" => self.push_char('-'),
            "deleteBegin" => self.deleted = true,
            "deleteEnd" => self.deleted = false,
            _ => {}
        }
        if empty {
            self.close(name);
        }
    }

    fn close(&mut self, name: &str) {
        match name {
            "t" => self.texts = self.texts.saturating_sub(1),
            "run" => self.runs = self.runs.saturating_sub(1),
            "p" => self.out.push(if self.cells > 0 { ' ' } else { '\n' }),
            "tc" => {
                self.cells = self.cells.saturating_sub(1);
                let kept = self.out.trim_end_matches(' ').len();
                self.out.truncate(kept);
                self.out.push('\t');
            }
            "tr" => {
                if self.out.ends_with('\t') {
                    self.out.pop();
                }
                self.out.push('\n');
            }
            "tbl" if !self.out.ends_with('\n') => {
                self.out.push('\n');
            }
            _ => {}
        }
    }
}

/// The text of one `Contents/sectionN.xml`, added to `text` before it is
/// tidied.
fn section_text(xml: &str, text: &mut Text) -> Result<(), String> {
    let mut reader = reader(xml);
    let mut depth = 0usize;
    let mut root = false;
    // The depth at which a left-out element was opened.
    let mut skip: Option<usize> = None;
    // A section starts with nothing open and not inside a deletion.
    text.cells = 0;
    text.texts = 0;
    text.runs = 0;
    text.deleted = false;
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|_| HWPX_DAMAGED)?;
        let ns = classify(&resolved)?;
        match event {
            Event::DocType(_) => return Err(HWPX_DAMAGED.into()),
            Event::Start(element) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(HWPX_DAMAGED.into());
                }
                let local = element.local_name();
                let name: &str = local.as_ref();
                if depth == 1 {
                    // Exactly one root, and it is the section.
                    if root || ns != Ns::Section || name != "sec" {
                        return Err(HWPX_DAMAGED.into());
                    }
                    root = true;
                    continue;
                }
                if skip.is_some() {
                    continue;
                }
                // Only the paragraph vocabulary carries body text.
                if ns != Ns::Paragraph || skipped(name) {
                    skip = Some(depth);
                    continue;
                }
                text.open(name, false);
            }
            Event::Empty(element) => {
                if depth == 0 || depth + 1 > MAX_XML_DEPTH {
                    return Err(HWPX_DAMAGED.into());
                }
                let local = element.local_name();
                let name: &str = local.as_ref();
                if skip.is_none() && ns == Ns::Paragraph && !skipped(name) {
                    text.open(name, true);
                }
            }
            Event::End(element) => {
                let local = element.local_name();
                if skip == Some(depth) {
                    skip = None;
                } else if skip.is_none() && depth > 1 {
                    text.close(local.as_ref());
                }
                depth = depth.checked_sub(1).ok_or(HWPX_DAMAGED)?;
            }
            Event::Text(content) => {
                if skip.is_none() {
                    text.push(&content.xml10_content())?;
                }
            }
            Event::GeneralRef(reference) => {
                let c = office_package::reference_char(&reference).map_err(damaged)?;
                if skip.is_none() {
                    let mut buffer = [0u8; 4];
                    text.push(c.encode_utf8(&mut buffer))?;
                }
            }
            Event::Eof => break,
            // CDATA (which Hancom does not write), comments, processing
            // instructions and the declaration carry no text of the document.
            _ => {}
        }
    }
    if !root || depth != 0 {
        return Err(HWPX_DAMAGED.into());
    }
    Ok(())
}

/// Small HWPX packages for the tests of this crate.
#[cfg(test)]
pub(crate) mod samples {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    pub(crate) const MIMETYPE: &str = "application/hwp+zip";

    /// `Contents/content.hpf` of the given manifest items (id, href) and
    /// spine (ids, in reading order).
    pub(crate) fn hpf(items: &[(&str, &str)], spine: &[&str]) -> String {
        let items: String = items
            .iter()
            .map(|(id, href)| {
                format!("<opf:item id=\"{id}\" href=\"{href}\" media-type=\"application/xml\"/>")
            })
            .collect();
        let spine: String = spine
            .iter()
            .map(|id| format!("<opf:itemref idref=\"{id}\" linear=\"yes\"/>"))
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?><opf:package xmlns:opf="http://www.idpf.org/2007/opf/" xmlns:hpf="http://www.hancom.co.kr/schema/2011/hpf" version="" unique-identifier="" id=""><opf:metadata><opf:title>메타 제목</opf:title></opf:metadata><opf:manifest>{items}</opf:manifest><opf:spine>{spine}</opf:spine></opf:package>"#
        )
    }

    /// A body section document around the given paragraphs.
    pub(crate) fn section(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
<hs:sec xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph" xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core">{body}</hs:sec>"#
        )
    }

    /// One paragraph of one run.
    pub(crate) fn paragraph(text: &str) -> String {
        format!("<hp:p><hp:run><hp:t>{text}</hp:t></hp:run></hp:p>")
    }

    /// A package of the given parts, each stored or deflated.
    pub(crate) fn package(parts: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(method);
        for (name, bytes) in parts {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// A package of the given manifest and body section documents (entry
    /// name, document), with the parts a Hancom document has beside them.
    pub(crate) fn package_of(
        manifest: &str,
        sections: &[(&str, &str)],
        method: CompressionMethod,
    ) -> Vec<u8> {
        let mut parts: Vec<(&str, &[u8])> = vec![
            ("mimetype", MIMETYPE.as_bytes()),
            ("version.xml", b"<hv:HCFVersion xmlns:hv=\"http://www.hancom.co.kr/hwpml/2011/version\"/>"),
            ("META-INF/container.xml", br#"<?xml version="1.0"?><ocf:container xmlns:ocf="urn:oasis:names:tc:opendocument:xmlns:container"><ocf:rootfiles><ocf:rootfile full-path="Contents/content.hpf" media-type="application/hwpml-package+xml"/></ocf:rootfiles></ocf:container>"#),
            ("Contents/content.hpf", manifest.as_bytes()),
            ("Contents/header.xml", "<hh:head xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\"><hh:t>머리 글자</hh:t></hh:head>".as_bytes()),
            ("Preview/PrvText.txt", "미리보기 글".as_bytes()),
            ("settings.xml", b"<ha:HWPApplicationSetting xmlns:ha=\"urn:x\"/>"),
            ("BinData/image1.png", &b"\x89PNG\r\n\x1a\nnot really"[..]),
        ];
        parts.extend(
            sections
                .iter()
                .map(|(name, document)| (*name, document.as_bytes())),
        );
        package(&parts, method)
    }

    /// A standard package whose sections are the given (name such as
    /// `section0`, body paragraphs), in the order of the spine. The header
    /// leads the spine as in a Hancom document.
    pub(crate) fn hwpx(sections: &[(&str, &str)], method: CompressionMethod) -> Vec<u8> {
        let hrefs: Vec<String> = sections
            .iter()
            .map(|(name, _)| format!("Contents/{name}.xml"))
            .collect();
        let mut items = vec![("header", "Contents/header.xml")];
        items.extend(
            sections
                .iter()
                .zip(&hrefs)
                .map(|((name, _), href)| (*name, href.as_str())),
        );
        let mut spine = vec!["header"];
        spine.extend(sections.iter().map(|(name, _)| *name));
        let documents: Vec<String> = sections.iter().map(|(_, body)| section(body)).collect();
        let parts: Vec<(&str, &str)> = hrefs
            .iter()
            .zip(&documents)
            .map(|(href, document)| (href.as_str(), document.as_str()))
            .collect();
        package_of(&hpf(&items, &spine), &parts, method)
    }
}

#[cfg(test)]
mod tests {
    use super::samples::{hpf, hwpx, package, package_of, paragraph, section, MIMETYPE};
    use super::*;
    use zip::CompressionMethod;

    fn both(sections: &[(&str, &str)]) -> String {
        let stored = extract_text(&hwpx(sections, CompressionMethod::Stored)).unwrap();
        let deflated = extract_text(&hwpx(sections, CompressionMethod::Deflated)).unwrap();
        assert_eq!(stored, deflated);
        stored
    }

    fn refused(body: &str) -> String {
        extract_text(&hwpx(&[("section0", body)], CompressionMethod::Deflated)).unwrap_err()
    }

    /// A package with one section `Contents/section0.xml` under the given
    /// manifest.
    fn with_manifest(manifest: &str) -> String {
        let document = section(&paragraph("글"));
        extract_text(&package_of(
            manifest,
            &[("Contents/section0.xml", document.as_str())],
            CompressionMethod::Deflated,
        ))
        .unwrap_err()
    }

    #[test]
    fn hwpx_sections_are_read_in_spine_order_and_everything_else_is_left_out() {
        let first = concat!(
            "<hp:p><hp:run><hp:secPr><hp:pagePr><hp:t>페이지 글</hp:t></hp:pagePr></hp:secPr>",
            "<hp:ctrl><hp:header><hp:subList><hp:p><hp:run><hp:t>머리말</hp:t></hp:run></hp:p></hp:subList></hp:header>",
            "<hp:footer><hp:subList><hp:p><hp:run><hp:t>꼬리말</hp:t></hp:run></hp:p></hp:subList></hp:footer></hp:ctrl></hp:run></hp:p>",
            "<hp:p id=\"1\"><hp:run><hp:t>첫 </hp:t></hp:run><hp:run charPrIDRef=\"3\"><hp:t>문단<hp:tab width=\"4000\" leader=\"0\" type=\"1\"/>탭 뒤<hp:lineBreak/>줄 바꿈 &lt;b&gt; &amp; &#xAC00;&#44032; 😀<hp:nbSpace/>끝</hp:t></hp:run></hp:p>",
            "<hp:p><hp:run><hp:ctrl><hp:footNote><hp:subList><hp:p><hp:run><hp:t>각주 글</hp:t></hp:run></hp:p></hp:subList></hp:footNote>",
            "<hp:hiddenComment><hp:subList><hp:p><hp:run><hp:t>숨은 설명</hp:t></hp:run></hp:p></hp:subList></hp:hiddenComment>",
            "<hp:fieldBegin type=\"HYPERLINK\"><hp:parameters><hp:stringParam>https://example.com/secret</hp:stringParam></hp:parameters></hp:fieldBegin></hp:ctrl>",
            "<hp:t>본문 이어</hp:t></hp:run></hp:p>",
            "<hp:p><hp:run><hp:t>남는<hp:deleteBegin Id=\"1\"/>지운<hp:deleteEnd Id=\"1\"/> 글</hp:t></hp:run></hp:p>",
            "<hp:p><hp:run><hp:pic id=\"1\"><hp:shapeComment>그림 설명</hp:shapeComment></hp:pic><hp:equation><hp:script>x^2</hp:script></hp:equation>",
            "<hp:rect><hp:drawText><hp:subList><hp:p><hp:run><hp:t>글상자</hp:t></hp:run></hp:p></hp:subList></hp:drawText></hp:rect>",
            "<hp:t>그림 뒤</hp:t></hp:run><hp:linesegarray><hp:lineseg textpos=\"0\"/></hp:linesegarray></hp:p>",
            "<hp:p/><hp:p/><hp:p/>",
            "<hs:note xmlns:hs=\"urn:other\"><hp:p><hp:run><hp:t>남의 글</hp:t></hp:run></hp:p></hs:note>",
        );
        let second = paragraph("둘째 구역");
        // Section numbers are not sequential, and the spine decides the
        // order; `section5` is in the package and the manifest but not in the
        // spine.
        let documents = [
            ("Contents/section10.xml", section(first)),
            ("Contents/section2.xml", section(&second)),
            ("Contents/section5.xml", section(&paragraph("쓰지 않는 구역"))),
        ];
        let manifest = hpf(
            &[
                ("header", "Contents/header.xml"),
                ("s2", "Contents/section2.xml"),
                ("s10", "Contents/section10.xml"),
                ("s5", "Contents/section5.xml"),
            ],
            &["header", "s10", "s2"],
        );
        let parts: Vec<(&str, &str)> = documents.iter().map(|(n, d)| (*n, d.as_str())).collect();
        let bytes = package_of(&manifest, &parts, CompressionMethod::Deflated);
        let text = extract_text(&bytes).unwrap();
        assert_eq!(
            text,
            "첫 문단\t탭 뒤\n줄 바꿈 <b> & 가가 😀 끝\n본문 이어\n남는 글\n글상자\n그림 뒤\n\n둘째 구역"
        );
        for absent in [
            "페이지 글", "머리말", "꼬리말", "각주 글", "숨은 설명", "example.com", "지운",
            "그림 설명", "x^2", "남의 글", "쓰지 않는 구역", "머리 글자", "미리보기", "메타 제목",
            "PNG",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
        // A reversed spine reverses the sections.
        let reversed = hwpx(
            &[("section1", &paragraph("뒤")), ("section0", &paragraph("앞"))],
            CompressionMethod::Stored,
        );
        assert_eq!(extract_text(&reversed).unwrap(), "뒤\n앞");
    }

    #[test]
    fn hwpx_table_cells_are_tab_separated_and_rows_are_lines() {
        let cell = |text: &str| {
            format!(
                "<hp:tc name=\"\" header=\"0\"><hp:subList><hp:p><hp:run><hp:t>{text}</hp:t></hp:run></hp:p></hp:subList><hp:cellAddr colAddr=\"0\" rowAddr=\"0\"/></hp:tc>"
            )
        };
        let row = |a: &str, b: &str| {
            format!(
                "<hp:tr>{}<hp:tc><hp:subList><hp:p><hp:run><hp:t>{b}</hp:t></hp:run></hp:p><hp:p><hp:run><hp:t>둘째 줄</hp:t></hp:run></hp:p></hp:subList></hp:tc></hp:tr>",
                cell(a)
            )
        };
        let table = format!(
            "<hp:p><hp:run><hp:tbl rowCnt=\"2\" colCnt=\"2\"><hp:sz width=\"1\" height=\"1\"/>{}{}</hp:tbl></hp:run></hp:p>",
            row("이름", "값"),
            row("가", "나")
        );
        let body = format!("{}{}{}", paragraph("앞"), table, paragraph("뒤"));
        assert_eq!(
            both(&[("section0", &body)]),
            "앞\n이름\t값 둘째 줄\n가\t나 둘째 줄\n\n뒤"
        );
    }

    #[test]
    fn hwpx_alternate_prefixes_and_namespaces() {
        let types_free_manifest = r#"<package xmlns="http://www.idpf.org/2007/opf"><manifest><item id="a" href="Contents/section0.xml"/><item id="b" href="Contents/section1.xml" media-type="text/xml"/></manifest><spine><itemref idref="b"/><itemref idref="a"/></spine></package>"#;
        let first = r#"<x:sec xmlns:x="http://www.hancom.co.kr/hwpml/2011/section" xmlns:y="http://www.hancom.co.kr/hwpml/2011/paragraph"><y:p><y:run><y:t>접두어</y:t></y:run></y:p></x:sec>"#;
        let second = r#"<sec xmlns="http://www.owpml.org/owpml/2024/section"><p xmlns="http://www.owpml.org/owpml/2024/paragraph"><run><t>기본 이름공간</t></run></p></sec>"#;
        let bytes = package_of(
            types_free_manifest,
            &[
                ("Contents/section0.xml", first),
                ("Contents/section1.xml", second),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap(), "기본 이름공간\n접두어");
        // The paragraph elements of no known vocabulary are not text.
        let foreign = r#"<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:q="urn:other"><q:p><q:run><q:t>남의 글</q:t></q:run></q:p></hs:sec>"#;
        let bytes = package_of(
            types_free_manifest,
            &[
                ("Contents/section0.xml", foreign),
                ("Contents/section1.xml", foreign),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_EMPTY);
    }

    #[test]
    fn hwpx_ambiguous_or_unsafe_manifests_are_refused() {
        let ok = |items: &[(&str, &str)], spine: &[&str]| with_manifest(&hpf(items, spine));
        let item = ("s0", "Contents/section0.xml");
        // Sanity: the same package is fine when the manifest is right.
        let document = section(&paragraph("글"));
        assert_eq!(
            extract_text(&package_of(
                &hpf(&[item], &["s0"]),
                &[("Contents/section0.xml", document.as_str())],
                CompressionMethod::Deflated,
            ))
            .unwrap(),
            "글"
        );
        for (items, spine) in [
            // Duplicate id, duplicate href, duplicate itemref, unknown idref.
            (vec![item, ("s0", "Contents/section1.xml")], vec!["s0"]),
            (vec![item, ("s1", "Contents/section0.xml")], vec!["s0"]),
            (vec![item], vec!["s0", "s0"]),
            (vec![item], vec!["s0", "nothing"]),
            // No section selected at all.
            (vec![("h", "Contents/header.xml")], vec!["h"]),
            (vec![item], vec![]),
            // Unsafe targets of the spine.
            (vec![("s0", "../Contents/section0.xml")], vec!["s0"]),
            (vec![("s0", "Contents/../Contents/section0.xml")], vec!["s0"]),
            (vec![("s0", "/Contents/section0.xml")], vec!["s0"]),
            (vec![("s0", "Contents\\section0.xml")], vec!["s0"]),
            (vec![("s0", "http://example.com/Contents/section0.xml")], vec!["s0"]),
            (vec![("s0", "file:///C:/Contents/section0.xml")], vec!["s0"]),
            (vec![("s0", "Contents/section0.xml#x")], vec!["s0"]),
            (vec![("s0", "Contents/section%30.xml")], vec!["s0"]),
            (vec![("h", "../../etc/passwd"), item], vec!["h", "s0"]),
        ] {
            assert_eq!(ok(&items, &spine), HWPX_DAMAGED, "{items:?} {spine:?}");
        }
        // Not a body section by its name: not read, and so no text.
        for href in ["Contents/Section0.xml", "Contents/section.xml", "Contents/section0.XML", "section0.xml", "Contents/sub/section0.xml"] {
            let bytes = package_of(
                &hpf(&[("s0", href)], &["s0"]),
                &[(href, document.as_str())],
                CompressionMethod::Deflated,
            );
            assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_DAMAGED, "{href}");
        }
        // A section the manifest selects but the package lacks.
        let bytes = package_of(&hpf(&[item], &["s0"]), &[], CompressionMethod::Deflated);
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_DAMAGED);
        // A section of a type that is not XML.
        let manifest = hpf(&[item], &["s0"]).replace("application/xml", "image/png");
        assert_eq!(with_manifest(&manifest), HWPX_DAMAGED);
        // Manifest or spine missing or repeated, a second root, a DTD.
        let good = hpf(&[item], &["s0"]);
        let no_spine = good.replace("<opf:spine><opf:itemref idref=\"s0\" linear=\"yes\"/></opf:spine>", "");
        let two_spines = good.replace("</opf:spine>", "</opf:spine><opf:spine/>");
        let two_manifests = good.replace("</opf:manifest>", "</opf:manifest><opf:manifest/>");
        let trailing = format!("{good}<opf:package xmlns:opf=\"http://www.idpf.org/2007/opf/\"/>");
        let dtd = good.replacen("?>", "?><!DOCTYPE opf:package [<!ENTITY x \"y\">]>", 1);
        let wrong_root = good.replace("opf:package", "opf:other");
        let foreign_ns = good.replace("http://www.idpf.org/2007/opf/", "urn:other");
        let broken = good.replace("</opf:manifest>", "");
        for manifest in [no_spine, two_spines, two_manifests, trailing, dtd, wrong_root, foreign_ns, broken] {
            assert_eq!(with_manifest(&manifest), HWPX_DAMAGED, "{manifest}");
        }
    }

    #[test]
    fn hwpx_package_must_be_a_standard_hancom_document() {
        let document = section(&paragraph("글"));
        let manifest = hpf(&[("s0", "Contents/section0.xml")], &["s0"]);
        let build = |mimetype: Option<&str>, manifest: Option<&str>| {
            let mut parts: Vec<(&str, &[u8])> = Vec::new();
            if let Some(mimetype) = mimetype {
                parts.push(("mimetype", mimetype.as_bytes()));
            }
            if let Some(manifest) = manifest {
                parts.push(("Contents/content.hpf", manifest.as_bytes()));
            }
            parts.push(("Contents/section0.xml", document.as_bytes()));
            extract_text(&package(&parts, CompressionMethod::Deflated))
        };
        assert_eq!(build(Some(MIMETYPE), Some(manifest.as_str())).unwrap(), "글");
        assert_eq!(
            build(Some("application/hwp+zip\n"), Some(manifest.as_str())).unwrap(),
            "글"
        );
        for (mimetype, manifest) in [
            (None, Some(manifest.as_str())),
            (Some("application/zip"), Some(manifest.as_str())),
            (Some("application/vnd.oasis.opendocument.text"), Some(manifest.as_str())),
            (Some(MIMETYPE), None),
        ] {
            assert_eq!(build(mimetype, manifest).unwrap_err(), HWPX_DAMAGED);
        }
        // The manifest under another name or case is not read.
        let bytes = package(
            &[
                ("mimetype", MIMETYPE.as_bytes()),
                ("contents/content.hpf", manifest.as_bytes()),
                ("Contents/section0.xml", document.as_bytes()),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_DAMAGED);
    }

    #[test]
    fn hwpx_with_a_dtd_an_unknown_entity_or_bad_xml_is_refused() {
        let dtd_document = format!(
            "<?xml version=\"1.0\"?><!DOCTYPE hs:sec [<!ENTITY x \"boom\">]>{}",
            section(&paragraph("&x;")).split_once("?>").unwrap().1
        );
        let manifest = hpf(&[("s0", "Contents/section0.xml")], &["s0"]);
        let with = |document: &[u8]| {
            extract_text(&package(
                &[
                    ("mimetype", MIMETYPE.as_bytes()),
                    ("Contents/content.hpf", manifest.as_bytes()),
                    ("Contents/section0.xml", document),
                ],
                CompressionMethod::Deflated,
            ))
            .unwrap_err()
        };
        assert_eq!(with(dtd_document.as_bytes()), HWPX_DAMAGED);
        assert_eq!(refused(&paragraph("&nbsp;")), HWPX_DAMAGED);
        assert_eq!(refused(&paragraph("&#0;")), HWPX_DAMAGED);
        assert_eq!(refused("<hp:p><hp:run><hp:t>열림</hp:run></hp:p>"), HWPX_DAMAGED);
        assert_eq!(refused("<hp:p>"), HWPX_DAMAGED);
        assert_eq!(refused("<hp:p><x:y/></hp:p>"), HWPX_DAMAGED);
        // Another root than hs:sec, two roots, not UTF-8.
        assert_eq!(with(b"<html><body>\xea\xb8\x80</body></html>"), HWPX_DAMAGED);
        let one = section(&paragraph("글"));
        assert_eq!(with(format!("{one}{one}").as_bytes()), HWPX_DAMAGED);
        assert_eq!(with(b"\xff\xfe<\x00h\x00"), HWPX_DAMAGED);
    }

    #[test]
    fn hwpx_without_text_or_with_too_deep_xml_or_too_much_text_is_refused() {
        assert_eq!(refused(""), HWPX_EMPTY);
        assert_eq!(refused("<hp:p><hp:run><hp:t>  </hp:t></hp:run></hp:p>"), HWPX_EMPTY);
        assert_eq!(refused("<hp:p><hp:run><hp:ctrl><hp:header/></hp:ctrl></hp:run></hp:p>"), HWPX_EMPTY);
        let nest = |levels: usize, inner: &str| {
            format!(
                "{}{inner}{}",
                "<hp:subList>".repeat(levels),
                "</hp:subList>".repeat(levels)
            )
        };
        assert_eq!(refused(&nest(MAX_XML_DEPTH, "")), HWPX_DAMAGED);
        assert_eq!(
            both(&[("section0", &nest(MAX_XML_DEPTH - 10, &paragraph("깊은 글")))]),
            "깊은 글"
        );
        let exact = paragraph(&"가".repeat(MAX_TEXT_CHARS));
        assert_eq!(both(&[("section0", &exact)]).chars().count(), MAX_TEXT_CHARS);
        let over = paragraph(&"가".repeat(MAX_TEXT_CHARS + 1));
        assert_eq!(refused(&over), HWPX_TEXT_TOO_LONG);
        // The bound is of all the sections together.
        let half = paragraph(&"가".repeat(MAX_TEXT_CHARS / 2 + 1));
        let bytes = hwpx(&[("section0", &half), ("section1", &half)], CompressionMethod::Deflated);
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_TEXT_TOO_LONG);
        // Too many sections.
        let names: Vec<String> = (0..=MAX_SECTIONS).map(|i| format!("section{i}")).collect();
        let sections: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
        let bytes = hwpx(&sections, CompressionMethod::Stored);
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_CONTENT_TOO_LARGE);
    }

    #[test]
    fn hwpx_archive_damage_and_bounds_are_refused() {
        let good = hwpx(&[("section0", &paragraph("글"))], CompressionMethod::Deflated);
        assert_eq!(extract_text(&good).unwrap(), "글");
        for bad in [
            Vec::new(),
            b"PK".to_vec(),
            b"PK\x03\x04".to_vec(),
            b"%PDF-1.7".to_vec(),
            // An old binary Hangul document.
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1".to_vec(),
            good[..good.len() / 2].to_vec(),
        ] {
            assert_eq!(extract_text(&bad).unwrap_err(), HWPX_DAMAGED, "{bad:?}");
        }
        // A changed byte of a stored section fails its checksum.
        let stored = hwpx(&[("section0", &paragraph("체크섬 확인용 글"))], CompressionMethod::Stored);
        let at = stored
            .windows("체크섬".len())
            .position(|window| window == "체크섬".as_bytes())
            .unwrap();
        let mut flipped = stored.clone();
        flipped[at] ^= 0x01;
        assert_eq!(extract_text(&flipped).unwrap_err(), HWPX_DAMAGED);

        let mut big = good.clone();
        big.resize(MAX_HWPX_BYTES + 1, 0);
        assert_eq!(extract_text(&big).unwrap_err(), HWPX_TOO_LARGE);

        // A manifest that inflates past its bound from a few bytes.
        let filler = vec![b' '; MAX_MANIFEST_BYTES as usize + 1];
        let bytes = package(
            &[
                ("mimetype", MIMETYPE.as_bytes()),
                ("Contents/content.hpf", &filler[..]),
            ],
            CompressionMethod::Deflated,
        );
        assert!(bytes.len() < 10_000);
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_CONTENT_TOO_LARGE);

        // Too many entries, a long entry name, an encrypted-looking mimetype.
        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| format!("x/{i}")).collect();
        let mut parts: Vec<(&str, &[u8])> = vec![("mimetype", MIMETYPE.as_bytes())];
        parts.extend(names.iter().map(|name| (name.as_str(), &b""[..])));
        assert_eq!(
            extract_text(&package(&parts, CompressionMethod::Stored)).unwrap_err(),
            HWPX_DAMAGED
        );
        let long = "a".repeat(MAX_ENTRY_NAME_BYTES + 1);
        let bytes = package(
            &[("mimetype", MIMETYPE.as_bytes()), (long.as_str(), &b"x"[..])],
            CompressionMethod::Stored,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_DAMAGED);
        let long_mimetype = "application/hwp+zip".repeat(10);
        let bytes = package(&[("mimetype", long_mimetype.as_bytes())], CompressionMethod::Stored);
        assert_eq!(extract_text(&bytes).unwrap_err(), HWPX_DAMAGED);
    }

    #[test]
    fn hwpx_control_characters_and_fixed_spaces() {
        assert_eq!(
            both(&[("section0", &paragraph("a&#x7;b\u{202e}c<hp:fwSpace/>d<hp:hyphen/>e"))]),
            "abc d-e"
        );
    }

    #[test]
    fn hwpx_names_and_previews() {
        assert!(is_hwpx_name("보고서.hwpx"));
        assert!(is_hwpx_name("A.HWPX"));
        for name in ["a.hwp", "a.hwt", "a.hml", ".hwpx", "hwpx", "a.hwpx.txt", "a.docx"] {
            assert!(!is_hwpx_name(name), "{name}");
        }
        assert_eq!(preview("  첫 줄\n\t둘째   줄 "), "첫 줄 둘째 줄");
        assert_eq!(preview(&"가".repeat(200)).chars().count(), PREVIEW_CHARS);
    }
}
