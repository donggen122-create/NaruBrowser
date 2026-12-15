//! The text of a PowerPoint presentation (`.pptx`) the user attaches to a
//! message of the new agent runtime, as plain UTF-8 text.
//!
//! As Microsoft Learn's "How to: Get all the text in all slides in a
//! presentation" does, the slides are those of the slide list of
//! `ppt/presentation.xml`, in its order, each found through its relationship
//! in `ppt/_rels/presentation.xml.rels`; the text is that of the DrawingML
//! paragraphs of the shapes of each slide. Each slide begins with a line
//! `[슬라이드 N]`, N its position in the list.
//!
//! Only `[Content_Types].xml` (the main part must be a standard
//! presentation, not a show, a template or a macro-enabled one), the
//! presentation, its relationships and the listed slides are opened. A slide
//! must be an internal part `ppt/slides/<name>.xml` of the slide content
//! type, listed once. Hidden slides, notes, masters and layouts, other
//! relationships and their targets, pictures, embedded objects, metadata and
//! macros are never read. A DTD or an entity other than the five XML ones
//! refuses the file.
//!
//! Every input is bounded: the archive, its number of entries and the length
//! of their names, the number of slides, the bytes actually decompressed of
//! each part and of all of them together, the depth of the XML and the length
//! of the text. This module performs no file I/O.

use crate::office_package::{self, reader, tidy, Package, PackageError};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, ResolveResult};
use std::collections::{HashMap, HashSet};

/// Most bytes of a `.pptx` (the bound of any staged upload).
pub const MAX_PPTX_BYTES: usize = crate::file_attach::MAX_STAGED_BYTES;
/// Most slides the slide list may name.
pub const MAX_SLIDES: usize = 1_000;
/// Most bytes `ppt/presentation.xml` or its relationships may decompress to.
pub const MAX_PRESENTATION_BYTES: u64 = 4 * 1024 * 1024;
/// Most bytes one slide may decompress to.
pub const MAX_SLIDE_BYTES: u64 = 16 * 1024 * 1024;
/// Most bytes all the parts read may decompress to together.
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// Most characters of the text that is kept.
pub const MAX_TEXT_CHARS: usize = 1_000_000;
/// Most characters of the preview a chip shows.
pub const PREVIEW_CHARS: usize = 80;

pub const PPTX_TOO_LARGE: &str = "PowerPoint 프레젠테이션은 32MB까지 첨부할 수 있습니다.";
pub const PPTX_DAMAGED: &str = "PowerPoint 프레젠테이션(.pptx)을 읽을 수 없습니다. 손상되었거나 표준 PowerPoint 프레젠테이션이 아닙니다.";
pub const PPTX_SLIDES_INVALID: &str = "PowerPoint 프레젠테이션의 슬라이드 목록이 올바르지 않아 읽을 수 없습니다. 없거나 중복되었거나 외부를 가리키는 슬라이드가 있습니다.";
pub const PPTX_TOO_MANY_SLIDES: &str =
    "PowerPoint 프레젠테이션의 슬라이드가 1,000장을 넘어 첨부할 수 없습니다.";
pub const PPTX_CONTENT_TOO_LARGE: &str =
    "PowerPoint 프레젠테이션의 내용이 너무 커서 첨부할 수 없습니다.";
pub const PPTX_TEXT_TOO_LONG: &str =
    "PowerPoint 프레젠테이션의 글이 1,000,000자를 넘어 첨부할 수 없습니다.";
pub const PPTX_EMPTY: &str = "PowerPoint 프레젠테이션에 읽을 수 있는 글이 없습니다.";

const PRESENTATION: &str = "ppt/presentation.xml";
const PRESENTATION_RELS: &str = "ppt/_rels/presentation.xml.rels";
const MAIN_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
const SLIDE_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
const SLIDE_RELATIONSHIP: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/slide",
];

/// Whether a cleaned file name ([`crate::file_attach::decode_name`]) is the
/// name of a `.pptx`.
pub fn is_pptx_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && extension.eq_ignore_ascii_case("pptx"),
        None => false,
    }
}

/// The plain text of a `.pptx`: each visible slide with text under a line
/// `[슬라이드 N]`, its paragraphs on lines of their own, the cells of a table
/// row separated by tabs, slides apart by an empty line. A refusal is a
/// Korean sentence for the chip.
pub fn extract_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_PPTX_BYTES {
        return Err(PPTX_TOO_LARGE.into());
    }
    let mut package = Package::open(bytes, MAX_TOTAL_BYTES).map_err(error)?;
    let types = package.content_types().map_err(error)?;
    if types.override_of("/ppt/presentation.xml").map_err(error)? != Some(MAIN_CONTENT_TYPE) {
        return Err(PPTX_DAMAGED.into());
    }
    let presentation = package
        .read(PRESENTATION, MAX_PRESENTATION_BYTES)
        .map_err(error)?;
    let ids = slide_ids(&presentation)?;
    drop(presentation);
    if ids.is_empty() {
        return Err(PPTX_EMPTY.into());
    }

    // Every listed slide is resolved before any is read.
    if !package.has(PRESENTATION_RELS) {
        return Err(PPTX_SLIDES_INVALID.into());
    }
    let rels = package
        .read(PRESENTATION_RELS, MAX_PRESENTATION_BYTES)
        .map_err(error)?;
    let rels = relationships(&rels)?;
    let mut seen = HashSet::new();
    let mut parts = Vec::with_capacity(ids.len());
    for id in &ids {
        let part = rels
            .get(id.as_str())
            .filter(|rel| !rel.external && SLIDE_RELATIONSHIP.contains(&rel.kind.as_str()))
            .and_then(|rel| slide_entry(&rel.target))
            .ok_or(PPTX_SLIDES_INVALID)?;
        let slide_type = types.type_of(&format!("/{part}")).map_err(error)?;
        if !seen.insert(part.to_ascii_lowercase())
            || slide_type != Some(SLIDE_CONTENT_TYPE)
            || !package.has(&part)
        {
            return Err(PPTX_SLIDES_INVALID.into());
        }
        parts.push(part);
    }
    drop(rels);

    let mut out = String::new();
    for (index, part) in parts.iter().enumerate() {
        let xml = package.read(part, MAX_SLIDE_BYTES).map_err(error)?;
        let Some(raw) = slide_text(&xml)? else {
            continue;
        };
        let text = tidy(&raw);
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("[슬라이드 {}]\n", index + 1));
        out.push_str(&text);
        if out.len() > MAX_TEXT_CHARS * 4 {
            return Err(PPTX_TEXT_TOO_LONG.into());
        }
    }
    if out.is_empty() {
        return Err(PPTX_EMPTY.into());
    }
    if out.chars().count() > MAX_TEXT_CHARS {
        return Err(PPTX_TEXT_TOO_LONG.into());
    }
    Ok(out)
}

/// The first characters of a text on one line, as a chip shows them.
pub fn preview(text: &str) -> String {
    office_package::preview(text, PREVIEW_CHARS)
}

/// The sentence of a refusal of the package.
fn error(error: PackageError) -> String {
    match error {
        PackageError::Damaged => PPTX_DAMAGED,
        PackageError::TooLarge => PPTX_CONTENT_TOO_LARGE,
    }
    .into()
}

/// The entry name of a slide relationship target: `slides/<name>.xml`
/// relative to `ppt/`, or `/ppt/slides/<name>.xml` from the package root.
/// Nothing else (other folders, `..`, escapes, URLs) is a slide.
fn slide_entry(target: &str) -> Option<String> {
    let name = target
        .strip_prefix("/ppt/slides/")
        .or_else(|| target.strip_prefix("slides/"))?;
    let stem = name.strip_suffix(".xml")?;
    let plain = !stem.is_empty()
        && !stem.starts_with('.')
        && name.len() <= 255
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    plain.then(|| format!("ppt/slides/{name}"))
}

const NS_PRESENTATION: [&str; 2] = [
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const NS_DRAWING: [&str; 2] = [
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];
const NS_RELATIONSHIP_ID: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
const NS_PACKAGE_RELATIONSHIPS: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships";
const NS_COMPAT: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

/// The vocabulary of a name, by its namespace and not by its prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    /// PresentationML (`p:`).
    Pml,
    /// DrawingML (`a:`).
    Dml,
    /// Relationship ids (`r:id`).
    RelId,
    /// A relationships part.
    Rels,
    Compat,
    Other,
}

fn classify(resolved: &ResolveResult<'_>) -> Result<Ns, String> {
    Ok(match office_package::namespace(resolved).map_err(error)? {
        Some(uri) if NS_PRESENTATION.contains(&uri) => Ns::Pml,
        Some(uri) if NS_DRAWING.contains(&uri) => Ns::Dml,
        Some(uri) if NS_RELATIONSHIP_ID.contains(&uri) => Ns::RelId,
        Some(NS_PACKAGE_RELATIONSHIPS) => Ns::Rels,
        Some(NS_COMPAT) => Ns::Compat,
        _ => Ns::Other,
    })
}

/// An element that opens, with what is needed to read its attributes.
struct Element<'a> {
    ns: Ns,
    name: &'a str,
    depth: usize,
    start: &'a BytesStart<'a>,
    resolver: &'a NamespaceResolver,
}

impl Element<'_> {
    fn is(&self, ns: Ns, name: &str) -> bool {
        self.ns == ns && self.name == name
    }

    /// An unqualified attribute.
    fn raw(&self, name: &str) -> Result<Option<String>, String> {
        office_package::attribute(self.start, name).map_err(error)
    }

    /// An attribute of a vocabulary, whatever prefix it is written with.
    fn get(&self, ns: Ns, name: &str) -> Result<Option<String>, String> {
        for attribute in self.start.attributes() {
            let attribute = attribute.map_err(|_| PPTX_DAMAGED)?;
            let (resolved, local) = self.resolver.resolve_attribute(attribute.key);
            if classify(&resolved)? == ns && local.as_ref() == name {
                return office_package::attribute_value(&attribute)
                    .map(Some)
                    .map_err(error);
            }
        }
        Ok(None)
    }
}

enum Step<'a> {
    Open(Element<'a>),
    /// An element that ends, at the depth it was opened.
    Close(Ns, &'a str, usize),
    Text(&'a str),
}

/// Reads a whole part whose one root is `root`, giving each step to
/// `visit`; an empty element opens and closes at once.
fn walk(
    xml: &str,
    root: (Ns, &str),
    mut visit: impl FnMut(Step<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let mut reader = reader(xml);
    let mut depth = 0usize;
    let mut rooted = false;
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|_| PPTX_DAMAGED)?;
        let ns = classify(&resolved)?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::DocType(_) => return Err(PPTX_DAMAGED.into()),
            Event::Start(start) | Event::Empty(start) => {
                depth += 1;
                if depth > office_package::MAX_XML_DEPTH {
                    return Err(PPTX_DAMAGED.into());
                }
                let local = start.local_name();
                let name: &str = local.as_ref();
                if depth == 1 {
                    if rooted || (ns, name) != root {
                        return Err(PPTX_DAMAGED.into());
                    }
                    rooted = true;
                }
                let resolver = reader.resolver();
                visit(Step::Open(Element {
                    ns,
                    name,
                    depth,
                    start: &start,
                    resolver,
                }))?;
                if empty {
                    visit(Step::Close(ns, name, depth))?;
                    depth -= 1;
                }
            }
            Event::End(end) => {
                let local = end.local_name();
                visit(Step::Close(ns, local.as_ref(), depth))?;
                depth = depth.checked_sub(1).ok_or(PPTX_DAMAGED)?;
            }
            Event::Text(content) => visit(Step::Text(&content.xml10_content()))?,
            Event::GeneralRef(reference) => {
                let c = office_package::reference_char(&reference).map_err(error)?;
                visit(Step::Text(c.encode_utf8(&mut [0u8; 4])))?;
            }
            Event::Eof => break,
            // CDATA, comments, processing instructions and the declaration.
            _ => {}
        }
    }
    if !rooted || depth != 0 {
        return Err(PPTX_DAMAGED.into());
    }
    Ok(())
}

/// The relationship ids of the slide list of `ppt/presentation.xml`, in its
/// order.
fn slide_ids(xml: &str) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    let mut lists = 0usize;
    let mut in_list = false;
    walk(xml, (Ns::Pml, "presentation"), |step| {
        match step {
            Step::Open(e) if e.depth == 2 && e.is(Ns::Pml, "sldIdLst") => {
                lists += 1;
                in_list = true;
            }
            Step::Open(e) if in_list && e.depth == 3 && e.is(Ns::Pml, "sldId") => {
                if ids.len() == MAX_SLIDES {
                    return Err(PPTX_TOO_MANY_SLIDES.into());
                }
                ids.push(e.get(Ns::RelId, "id")?.ok_or(PPTX_SLIDES_INVALID)?);
            }
            Step::Close(_, _, 2) => in_list = false,
            _ => {}
        }
        Ok(())
    })?;
    if lists > 1 {
        return Err(PPTX_SLIDES_INVALID.into());
    }
    Ok(ids)
}

struct Relationship {
    kind: String,
    target: String,
    external: bool,
}

/// The relationships of a relationships part, by id; an id given twice is
/// refused.
fn relationships(xml: &str) -> Result<HashMap<String, Relationship>, String> {
    let mut rels = HashMap::new();
    walk(xml, (Ns::Rels, "Relationships"), |step| {
        if let Step::Open(e) = step {
            if e.depth == 2 && e.is(Ns::Rels, "Relationship") {
                let id = e.raw("Id")?.ok_or(PPTX_DAMAGED)?;
                let rel = Relationship {
                    kind: e.raw("Type")?.unwrap_or_default(),
                    target: e.raw("Target")?.unwrap_or_default(),
                    external: e.raw("TargetMode")?.is_some_and(|mode| mode != "Internal"),
                };
                if rels.insert(id, rel).is_some() {
                    return Err(PPTX_SLIDES_INVALID.into());
                }
            }
        }
        Ok(())
    })?;
    Ok(rels)
}

/// Elements of a shape tree whose whole content is left out: pictures,
/// embedded objects, extensions, the non-visual properties (names,
/// descriptions, hyperlinks) and the fallback of alternate content.
fn skipped(e: &Element<'_>) -> bool {
    match e.ns {
        Ns::Pml => matches!(
            e.name,
            "pic" | "oleObj" | "extLst" | "nvSpPr" | "nvGrpSpPr" | "nvGraphicFramePr" | "nvCxnSpPr"
        ),
        Ns::Dml => e.name == "extLst",
        Ns::Compat => e.name == "Fallback",
        _ => false,
    }
}

/// The text of a slide before it is tidied, or `None` for a hidden slide.
/// Only the shape tree (`p:cSld/p:spTree`) is read.
fn slide_text(xml: &str) -> Result<Option<String>, String> {
    let mut out = String::new();
    let mut hidden = false;
    // The depth at which a left-out element was opened.
    let mut skip: Option<usize> = None;
    // Open `a:t` and `a:tc`.
    let mut texts = 0usize;
    let mut cells = 0usize;
    walk(xml, (Ns::Pml, "sld"), |step| {
        match step {
            Step::Open(e) => {
                if skip.is_some() {
                    return Ok(());
                }
                let outside = match e.depth {
                    1 => {
                        hidden = e
                            .raw("show")?
                            .is_some_and(|show| show == "0" || show == "false");
                        false
                    }
                    2 => !e.is(Ns::Pml, "cSld"),
                    3 => !e.is(Ns::Pml, "spTree"),
                    _ => skipped(&e),
                };
                if outside || hidden {
                    skip = Some(e.depth);
                    return Ok(());
                }
                match (e.ns, e.name) {
                    (Ns::Dml, "t") => texts += 1,
                    (Ns::Dml, "tc") => cells += 1,
                    (Ns::Dml, "br") => out.push('\n'),
                    _ => {}
                }
            }
            Step::Close(ns, name, depth) => {
                if skip.is_some() {
                    if skip == Some(depth) {
                        skip = None;
                    }
                    return Ok(());
                }
                match (ns, name) {
                    (Ns::Dml, "t") => texts = texts.saturating_sub(1),
                    (Ns::Dml, "p") => out.push(if cells > 0 { ' ' } else { '\n' }),
                    (Ns::Dml, "tc") => {
                        cells = cells.saturating_sub(1);
                        let kept = out.trim_end_matches(' ').len();
                        out.truncate(kept);
                        out.push('\t');
                    }
                    (Ns::Dml, "tr") => {
                        if out.ends_with('\t') {
                            out.pop();
                        }
                        out.push('\n');
                    }
                    (Ns::Dml, "tbl") if !out.ends_with('\n') => out.push('\n'),
                    _ => {}
                }
            }
            Step::Text(text) => {
                if skip.is_none() && texts > 0 {
                    out.push_str(text);
                    // A bound of the memory; the exact count is taken at the end.
                    if out.len() > MAX_TEXT_CHARS * 4 {
                        return Err(PPTX_TEXT_TOO_LONG.into());
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok((!hidden).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docx_text::samples::package;
    use zip::CompressionMethod;

    const NS: &str = r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;
    const NOTES_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml";

    /// A slide of the given shapes; the root may carry more attributes.
    fn slide(attributes: &str, shapes: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld {NS}{attributes}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr><p:timing><a:t>시간</a:t></p:timing></p:sld>"#
        )
    }

    /// A slide of one text box of one-run paragraphs, its name and
    /// description and hyperlink beside it.
    fn text_slide(paragraphs: &[&str]) -> String {
        let body: String = paragraphs
            .iter()
            .map(|t| format!(r#"<a:p><a:r><a:rPr lang="ko-KR"/><a:t>{t}</a:t></a:r></a:p>"#))
            .collect();
        slide(
            "",
            &format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="제목 1" descr="설명"><a:hlinkClick r:id="rId9"/></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{body}</p:txBody></p:sp>"#
            ),
        )
    }

    /// A slide relationship.
    fn rel(id: &str, target: &str) -> String {
        format!(
            r#"<Relationship Id="{id}" Type="{}" Target="{target}"/>"#,
            SLIDE_RELATIONSHIP[0]
        )
    }

    /// The parts of a package: the slide list (relationship ids in order),
    /// the slide relationships, and the slides with an override each, beside
    /// a master, notes, a hyperlink, metadata and a picture.
    fn parts(ids: &[&str], rels: &str, slides: &[(&str, &str)]) -> Vec<(String, String)> {
        let list: String = ids
            .iter()
            .enumerate()
            .map(|(i, id)| format!(r#"<p:sldId id="{}" r:id="{id}"/>"#, 256 + i))
            .collect();
        let overrides: String = slides
            .iter()
            .map(|(name, _)| {
                format!(r#"<Override PartName="/{name}" ContentType="{SLIDE_CONTENT_TYPE}"/>"#)
            })
            .collect();
        let mut parts = vec![
            (
                "[Content_Types].xml".to_owned(),
                format!(
                    r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="{MAIN_CONTENT_TYPE}"/><Override PartName="/ppt/notesSlides/notesSlide1.xml" ContentType="{NOTES_TYPE}"/>{overrides}</Types>"#
                ),
            ),
            (
                PRESENTATION.to_owned(),
                format!(
                    r#"<?xml version="1.0"?><p:presentation {NS}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rIdM"/></p:sldMasterIdLst><p:sldIdLst>{list}</p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#
                ),
            ),
            (
                PRESENTATION_RELS.to_owned(),
                format!(
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdM" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/><Relationship Id="rIdH" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/secret" TargetMode="External"/>{rels}</Relationships>"#
                ),
            ),
            (
                "ppt/slideMasters/slideMaster1.xml".to_owned(),
                text_slide(&["마스터 글"])
                    .replace("p:sld ", "p:sldMaster ")
                    .replace("</p:sld>", "</p:sldMaster>"),
            ),
            (
                "ppt/notesSlides/notesSlide1.xml".to_owned(),
                text_slide(&["발표자 노트"]),
            ),
            (
                "docProps/core.xml".to_owned(),
                "<cp:coreProperties><dc:creator>author name</dc:creator></cp:coreProperties>"
                    .to_owned(),
            ),
            (
                "ppt/media/image1.png".to_owned(),
                "PNG not really".to_owned(),
            ),
        ];
        parts.extend(
            slides
                .iter()
                .map(|(name, xml)| (name.to_string(), xml.to_string())),
        );
        parts
    }

    fn build(parts: &[(String, String)]) -> Vec<u8> {
        let parts: Vec<(&str, &[u8])> = parts
            .iter()
            .map(|(name, xml)| (name.as_str(), xml.as_bytes()))
            .collect();
        package(&parts, CompressionMethod::Deflated)
    }

    /// A package whose slide list is `(id, target)` in order.
    fn deck(list: &[(&str, &str)], slides: &[(&str, &str)]) -> Vec<u8> {
        let ids: Vec<&str> = list.iter().map(|(id, _)| *id).collect();
        let rels: String = list.iter().map(|(id, target)| rel(id, target)).collect();
        build(&parts(&ids, &rels, slides))
    }

    #[test]
    fn pptx_slides_follow_the_slide_list_not_file_names() {
        let (one, two, three) = (
            text_slide(&["첫 파일"]),
            text_slide(&["둘째 파일"]),
            text_slide(&["목록 밖"]),
        );
        let bytes = deck(
            &[
                ("rId3", "/ppt/slides/slide2.xml"),
                ("rId2", "slides/slide1.xml"),
            ],
            &[
                ("ppt/slides/slide1.xml", one.as_str()),
                ("ppt/slides/slide2.xml", two.as_str()),
                // In the package but not in the list.
                ("ppt/slides/slide3.xml", three.as_str()),
            ],
        );
        let text = extract_text(&bytes).unwrap();
        assert_eq!(text, "[슬라이드 1]\n둘째 파일\n\n[슬라이드 2]\n첫 파일");
        for absent in [
            "목록 밖",
            "마스터",
            "노트",
            "author",
            "PNG",
            "example.com",
            "제목 1",
            "설명",
            "시간",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn pptx_korean_paragraphs_breaks_tables_and_groups() {
        let shapes = concat!(
            r#"<p:sp><p:txBody><a:bodyPr/><a:p><a:r><a:t>첫 </a:t></a:r><a:r><a:rPr b="1"/><a:t>문단</a:t></a:r>"#,
            r#"<a:br/><a:r><a:t>줄 바꿈 &amp; &#xAC00;</a:t></a:r><a:fld type="slidenum"><a:t>3</a:t></a:fld></a:p>"#,
            "<a:p/><a:p><a:r><a:t>둘째\t문단</a:t></a:r></a:p></p:txBody></p:sp>",
            r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="표 3"/></p:nvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblGrid/>"#,
            "<a:tr><a:tc><a:txBody><a:p><a:r><a:t>이름</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>값</a:t></a:r></a:p><a:p><a:r><a:t>둘째 줄</a:t></a:r></a:p></a:txBody></a:tc></a:tr>",
            "<a:tr><a:tc><a:txBody><a:p><a:r><a:t>가</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p/></a:txBody></a:tc></a:tr>",
            "</a:tbl></a:graphicData></a:graphic></p:graphicFrame>",
            "<p:grpSp><p:sp><p:txBody><a:p><a:r><a:t>묶음 안</a:t></a:r></a:p></p:txBody></p:sp></p:grpSp>",
            r#"<p:pic><p:nvPicPr><p:cNvPr id="5" name="그림" descr="그림 설명"/></p:nvPicPr><p:blipFill><a:blip r:embed="rId7"/></p:blipFill></p:pic>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="p14"><p:sp><p:txBody><a:p><a:r><a:t>선택</a:t></a:r></a:p></p:txBody></p:sp></mc:Choice>"#,
            "<mc:Fallback><p:sp><p:txBody><a:p><a:r><a:t>대체</a:t></a:r></a:p></p:txBody></p:sp></mc:Fallback></mc:AlternateContent>",
            r#"<p:sp><p:txBody><q:p xmlns:q="urn:other"><q:r><q:t>남의 글</q:t></q:r></q:p></p:txBody></p:sp>"#,
        );
        let xml = slide("", shapes);
        let bytes = deck(
            &[("rId2", "slides/slide1.xml")],
            &[("ppt/slides/slide1.xml", xml.as_str())],
        );
        assert_eq!(
            extract_text(&bytes).unwrap(),
            "[슬라이드 1]\n첫 문단\n줄 바꿈 & 가3\n\n둘째\t문단\n이름\t값 둘째 줄\n가\n묶음 안\n선택"
        );
    }

    #[test]
    fn pptx_hidden_and_empty_slides_are_skipped_keeping_positions() {
        let (one, hidden, empty, four) = (
            text_slide(&["하나"]),
            text_slide(&["숨긴 슬라이드"]).replacen("<p:sld ", r#"<p:sld show="0" "#, 1),
            slide("", ""),
            text_slide(&["넷"]),
        );
        let bytes = deck(
            &[
                ("rId2", "slides/slide1.xml"),
                ("rId3", "slides/slide2.xml"),
                ("rId4", "slides/slide3.xml"),
                ("rId5", "slides/slide4.xml"),
            ],
            &[
                ("ppt/slides/slide1.xml", one.as_str()),
                ("ppt/slides/slide2.xml", hidden.as_str()),
                ("ppt/slides/slide3.xml", empty.as_str()),
                ("ppt/slides/slide4.xml", four.as_str()),
            ],
        );
        assert_eq!(
            extract_text(&bytes).unwrap(),
            "[슬라이드 1]\n하나\n\n[슬라이드 4]\n넷"
        );
        // Only hidden or empty slides, or none at all, is no text.
        let bytes = deck(
            &[("rId3", "slides/slide2.xml"), ("rId4", "slides/slide3.xml")],
            &[
                ("ppt/slides/slide2.xml", hidden.as_str()),
                ("ppt/slides/slide3.xml", empty.as_str()),
            ],
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), PPTX_EMPTY);
        assert_eq!(extract_text(&deck(&[], &[])).unwrap_err(), PPTX_EMPTY);
    }

    #[test]
    fn pptx_alternate_prefixes_and_strict_namespaces() {
        let strict = concat!(
            r#"<x:sld xmlns:x="http://purl.oclc.org/ooxml/presentationml/main" xmlns:d="http://purl.oclc.org/ooxml/drawingml/main">"#,
            "<x:cSld><x:spTree><x:sp><x:txBody><d:p><d:r><d:t>엄격한 글</d:t></d:r></d:p></x:txBody></x:sp></x:spTree></x:cSld></x:sld>"
        );
        let types = format!(
            r#"<t:Types xmlns:t="http://schemas.openxmlformats.org/package/2006/content-types"><t:Override PartName="/PPT/Presentation.xml" ContentType="{MAIN_CONTENT_TYPE}"/><t:Default Extension="xml" ContentType="{SLIDE_CONTENT_TYPE}"/></t:Types>"#
        );
        let presentation = r#"<k:presentation xmlns:k="http://purl.oclc.org/ooxml/presentationml/main" xmlns:rel="http://purl.oclc.org/ooxml/officeDocument/relationships"><k:sldIdLst><k:sldId id="256" rel:id="s1"/></k:sldIdLst></k:presentation>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="s1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/slide" Target="slides/a.xml"/></Relationships>"#;
        let bytes = package(
            &[
                ("[Content_Types].xml", types.as_bytes()),
                ("ppt/presentation.xml", presentation.as_bytes()),
                ("ppt/_rels/presentation.xml.rels", rels.as_bytes()),
                ("ppt/slides/a.xml", strict.as_bytes()),
            ],
            CompressionMethod::Stored,
        );
        assert_eq!(extract_text(&bytes).unwrap(), "[슬라이드 1]\n엄격한 글");
    }

    #[test]
    fn pptx_missing_external_duplicate_or_foreign_slide_refs_are_refused() {
        let xml = text_slide(&["글"]);
        let slides = [("ppt/slides/slide1.xml", xml.as_str())];
        let good = rel("rId2", "slides/slide1.xml");
        assert!(extract_text(&build(&parts(&["rId2"], &good, &slides))).is_ok());

        let mut cases = vec![
            // An id with no relationship, the same id twice, and ids of
            // other relationships (a master, an external hyperlink).
            build(&parts(&["rId2", "rId9"], &good, &slides)),
            build(&parts(&["rId2", "rId2"], &good, &slides)),
            build(&parts(&["rIdM"], &good, &slides)),
            build(&parts(&["rIdH"], &good, &slides)),
            // An id given twice in the relationships.
            build(&parts(&["rId2"], &format!("{good}{good}"), &slides)),
            // A slide relationship to an external target.
            build(&parts(
                &["rId5"],
                &rel("rId5", "slides/slide1.xml").replace("/>", r#" TargetMode="External"/>"#),
                &slides,
            )),
            // The same part by two ids, relative and absolute.
            deck(
                &[
                    ("rId2", "slides/slide1.xml"),
                    ("rId3", "/ppt/slides/slide1.xml"),
                ],
                &slides,
            ),
            // A listed slide that is not in the package.
            deck(
                &[("rId2", "slides/slide1.xml"), ("rId3", "slides/slide2.xml")],
                &slides,
            ),
        ];
        // Targets outside the slides folder or the package.
        for target in [
            "../ppt/slides/slide1.xml",
            "slides/../slides/slide1.xml",
            "notesSlides/notesSlide1.xml",
            "slides/sub/slide1.xml",
            "https://example.com/slide1.xml",
            "slides%2Fslide1.xml",
            "C:\\slides\\slide1.xml",
        ] {
            cases.push(deck(&[("rId2", target)], &slides));
        }
        // A slide part whose content type is not a slide.
        let mut wrong_type = parts(&["rId2"], &good, &slides);
        wrong_type[0].1 = wrong_type[0].1.replace(
            &format!(r#"/ppt/slides/slide1.xml" ContentType="{SLIDE_CONTENT_TYPE}""#),
            &format!(r#"/ppt/slides/slide1.xml" ContentType="{NOTES_TYPE}""#),
        );
        cases.push(build(&wrong_type));
        // A slide entry without its relationship id, and no relationships.
        let mut no_id = parts(&["rId2"], &good, &slides);
        no_id[1].1 = no_id[1].1.replace(r#" r:id="rId2""#, "");
        cases.push(build(&no_id));
        let mut no_rels = parts(&["rId2"], &good, &slides);
        no_rels.retain(|(name, _)| name != PRESENTATION_RELS);
        cases.push(build(&no_rels));

        for (i, bytes) in cases.iter().enumerate() {
            assert_eq!(
                extract_text(bytes).unwrap_err(),
                PPTX_SLIDES_INVALID,
                "case {i}"
            );
        }
    }

    #[test]
    fn pptx_package_must_be_a_standard_presentation() {
        let xml = text_slide(&["글"]);
        let slides = [("ppt/slides/slide1.xml", xml.as_str())];
        let good = rel("rId2", "slides/slide1.xml");
        for kind in [
            "presentation.macroEnabled.main+xml",
            "slideshow.main+xml",
            "template.main+xml",
        ] {
            let mut p = parts(&["rId2"], &good, &slides);
            p[0].1 = p[0].1.replace("presentation.main+xml", kind);
            assert_eq!(
                extract_text(&build(&p)).unwrap_err(),
                PPTX_DAMAGED,
                "{kind}"
            );
        }
        // A DTD, an unknown entity, or bad XML in a slide.
        for bad in [
            format!("<!DOCTYPE p:sld []>{xml}"),
            xml.replace("<a:t>글", "<a:t>&nbsp;글"),
            xml.replace("</a:t>", ""),
        ] {
            let p = parts(&["rId2"], &good, &[("ppt/slides/slide1.xml", bad.as_str())]);
            assert_eq!(extract_text(&build(&p)).unwrap_err(), PPTX_DAMAGED);
        }
        // A Word document, not a package, or too large.
        let docx = crate::docx_text::samples::docx("<w:p/>", CompressionMethod::Deflated);
        assert_eq!(extract_text(&docx).unwrap_err(), PPTX_DAMAGED);
        assert_eq!(extract_text(b"%PDF-1.7").unwrap_err(), PPTX_DAMAGED);
        let mut big = build(&parts(&["rId2"], &good, &slides));
        big.resize(MAX_PPTX_BYTES + 1, 0);
        assert_eq!(extract_text(&big).unwrap_err(), PPTX_TOO_LARGE);
    }

    #[test]
    fn pptx_slide_count_and_text_are_bounded() {
        let ids: Vec<String> = (0..=MAX_SLIDES).map(|i| format!("rId{i}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            extract_text(&build(&parts(&ids, "", &[]))).unwrap_err(),
            PPTX_TOO_MANY_SLIDES
        );
        let text = "가".repeat(MAX_TEXT_CHARS);
        let long = text_slide(&[text.as_str()]);
        let bytes = deck(
            &[("rId2", "slides/slide1.xml")],
            &[("ppt/slides/slide1.xml", long.as_str())],
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), PPTX_TEXT_TOO_LONG);
    }

    #[test]
    fn pptx_names() {
        assert!(is_pptx_name("발표.pptx"));
        assert!(is_pptx_name("A.PPTX"));
        for name in ["a.ppt", "a.pptm", "a.potx", "a.ppsx", ".pptx", "a.pptx.txt"] {
            assert!(!is_pptx_name(name), "{name}");
        }
        assert_eq!(preview("[슬라이드 1]\n첫 줄"), "[슬라이드 1] 첫 줄");
    }
}
