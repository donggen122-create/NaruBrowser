//! The text of a Word document (`.docx`) the user attaches to a message of
//! the new agent runtime. The document is turned into plain UTF-8 text here,
//! before it is staged, and only that text is kept: the staged file is an
//! ordinary text attachment that `read_file` reads like any other.
//!
//! Only two parts of the package are opened: `[Content_Types].xml`, to see
//! that `/word/document.xml` is the main part of a standard Word document
//! (not a macro-enabled one or a template), and `word/document.xml` itself.
//! Relationships, external targets, embedded objects and pictures, comments,
//! headers, footnotes, metadata and macros are never read. The text of
//! paragraphs and tables (runs, tabs, breaks) is taken; tracked deletions,
//! field instructions, drawings and alternate content fallbacks are left
//! out. A DTD or an entity other than the five XML ones refuses the file.
//! Nothing is interpreted as HTML: the result is plain text.
//!
//! Every input is bounded: the archive, its number of entries and the length
//! of their names, the bytes actually decompressed of each part, the depth of
//! the XML and the length of the text. This module performs no file I/O.

use crate::office_package::{self, reader, tidy, Package, PackageError};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, ResolveResult};

/// Most bytes of a `.docx` (the bound of any staged upload).
pub const MAX_DOCX_BYTES: usize = crate::file_attach::MAX_STAGED_BYTES;
/// Most entries the package may list.
pub const MAX_ENTRIES: usize = office_package::MAX_ENTRIES;
/// Most bytes of one entry name.
pub const MAX_ENTRY_NAME_BYTES: usize = office_package::MAX_ENTRY_NAME_BYTES;
/// Most bytes `[Content_Types].xml` may decompress to.
pub const MAX_CONTENT_TYPES_BYTES: u64 = office_package::MAX_CONTENT_TYPES_BYTES;
/// Most bytes `word/document.xml` may decompress to.
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Most elements open at once.
pub const MAX_XML_DEPTH: usize = office_package::MAX_XML_DEPTH;
/// Most fields open at once.
const MAX_FIELD_DEPTH: usize = 64;
/// Most characters of the text that is kept.
pub const MAX_TEXT_CHARS: usize = 1_000_000;
/// Most characters of the preview a chip shows.
pub const PREVIEW_CHARS: usize = 80;

pub const DOCX_TOO_LARGE: &str = "Word 문서는 32MB까지 첨부할 수 있습니다.";
pub const DOCX_DAMAGED: &str =
    "Word 문서(.docx)를 읽을 수 없습니다. 손상되었거나 표준 Word 문서가 아닙니다.";
pub const DOCX_CONTENT_TOO_LARGE: &str = "Word 문서의 본문이 너무 커서 첨부할 수 없습니다.";
pub const DOCX_TEXT_TOO_LONG: &str = "Word 문서의 글이 1,000,000자를 넘어 첨부할 수 없습니다.";
pub const DOCX_EMPTY: &str = "Word 문서에 읽을 수 있는 글이 없습니다.";

const DOCUMENT: &str = "word/document.xml";
const DOCUMENT_PART: &str = "/word/document.xml";
const MAIN_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";

/// Whether a cleaned file name ([`crate::file_attach::decode_name`]) is the
/// name of a `.docx`.
pub fn is_docx_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && extension.eq_ignore_ascii_case("docx"),
        None => false,
    }
}

/// The plain text of a `.docx`: paragraphs on lines of their own, the cells
/// of a table row separated by tabs. A refusal is a Korean sentence for the
/// chip.
pub fn extract_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_DOCX_BYTES {
        return Err(DOCX_TOO_LARGE.into());
    }
    let mut package =
        Package::open(bytes, MAX_CONTENT_TYPES_BYTES + MAX_DOCUMENT_BYTES).map_err(error)?;
    // `/word/document.xml` is the main part of a standard Word document (not
    // a macro-enabled one or a template).
    let types = package.content_types().map_err(error)?;
    if types.override_of(DOCUMENT_PART).map_err(error)? != Some(MAIN_CONTENT_TYPE) {
        return Err(DOCX_DAMAGED.into());
    }
    let document = package.read(DOCUMENT, MAX_DOCUMENT_BYTES).map_err(error)?;
    drop(package);
    let raw = document_text(&document)?;
    drop(document);
    let text = tidy(&raw);
    if text.is_empty() {
        return Err(DOCX_EMPTY.into());
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(DOCX_TEXT_TOO_LONG.into());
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
        PackageError::Damaged => DOCX_DAMAGED,
        PackageError::TooLarge => DOCX_CONTENT_TOO_LARGE,
    }
    .into()
}

fn damaged(_: PackageError) -> String {
    DOCX_DAMAGED.into()
}

const NS_WORD: [&str; 2] = [
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const NS_MATH: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/math",
    "http://purl.oclc.org/ooxml/officeDocument/math",
];
const NS_COMPAT: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

/// The vocabulary an element or attribute belongs to, by its namespace and
/// not by the prefix a producer chose.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    Word,
    Math,
    Compat,
    Other,
}

fn classify(resolved: &ResolveResult<'_>) -> Result<Ns, String> {
    Ok(match office_package::namespace(resolved).map_err(damaged)? {
        Some(uri) if NS_WORD.contains(&uri) => Ns::Word,
        Some(uri) if NS_MATH.contains(&uri) => Ns::Math,
        Some(NS_COMPAT) => Ns::Compat,
        _ => Ns::Other,
    })
}

/// The value of an attribute of a vocabulary, by its local name, whatever
/// prefix it is written with.
fn namespaced_attribute(
    resolver: &NamespaceResolver,
    element: &BytesStart<'_>,
    vocabulary: Ns,
    name: &str,
) -> Result<Option<String>, String> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|_| DOCX_DAMAGED)?;
        let (resolved, local) = resolver.resolve_attribute(attribute.key);
        if classify(&resolved)? == vocabulary && local.as_ref() == name {
            return office_package::attribute_value(&attribute).map(Some).map_err(error);
        }
    }
    Ok(None)
}

/// Elements whose whole content is left out: tracked deletions and moves,
/// field instructions, drawings, VML pictures, embedded objects and the
/// fallback of alternate content (which repeats the choice).
fn skipped(ns: Ns, name: &str) -> bool {
    match ns {
        Ns::Word => matches!(
            name,
            "del"
                | "moveFrom"
                | "delText"
                | "instrText"
                | "delInstrText"
                | "drawing"
                | "pict"
                | "object"
                | "sectPr"
        ),
        Ns::Compat => name == "Fallback",
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    /// Between `begin` and `separate`: the instruction.
    Instruction,
    /// Between `separate` and `end`: the result, which is text.
    Result,
}

struct Text {
    out: String,
    /// Open `w:tc`.
    cells: usize,
    /// Open `w:t` / `m:t`.
    texts: usize,
    /// Open `w:r` / `m:r`.
    runs: usize,
    fields: Vec<Field>,
}

impl Text {
    fn in_instruction(&self) -> bool {
        self.fields.contains(&Field::Instruction)
    }

    fn push(&mut self, text: &str) -> Result<(), String> {
        if self.texts == 0 || self.in_instruction() {
            return Ok(());
        }
        self.out.push_str(text);
        // A bound of the memory; the exact count is taken at the end.
        if self.out.len() > MAX_TEXT_CHARS * 4 {
            return Err(DOCX_TEXT_TOO_LONG.into());
        }
        Ok(())
    }

    fn push_char(&mut self, c: char) {
        if self.runs > 0 && !self.in_instruction() {
            self.out.push(c);
        }
    }

    fn field_char(
        &mut self,
        resolver: &NamespaceResolver,
        element: &BytesStart<'_>,
    ) -> Result<(), String> {
        match namespaced_attribute(resolver, element, Ns::Word, "fldCharType")?.as_deref() {
            Some("begin") => {
                if self.fields.len() >= MAX_FIELD_DEPTH {
                    return Err(DOCX_DAMAGED.into());
                }
                self.fields.push(Field::Instruction);
            }
            Some("separate") => {
                if let Some(last) = self.fields.last_mut() {
                    *last = Field::Result;
                }
            }
            Some("end") => {
                self.fields.pop();
            }
            _ => {}
        }
        Ok(())
    }

    /// An element that starts (`empty`: and ends at once).
    fn open(
        &mut self,
        ns: Ns,
        name: &str,
        resolver: &NamespaceResolver,
        element: &BytesStart<'_>,
        empty: bool,
    ) -> Result<(), String> {
        match (ns, name) {
            (Ns::Word | Ns::Math, "t") if !empty => self.texts += 1,
            (Ns::Word | Ns::Math, "r") if !empty => self.runs += 1,
            (Ns::Word, "tc") if !empty => self.cells += 1,
            (Ns::Word, "tab" | "ptab") => self.push_char('\t'),
            (Ns::Word, "br" | "cr") => self.push_char('\n'),
            (Ns::Word, "noBreakHyphen") => self.push_char('-'),
            (Ns::Word, "fldChar") => self.field_char(resolver, element)?,
            _ => {}
        }
        if empty {
            self.close(ns, name);
        }
        Ok(())
    }

    fn close(&mut self, ns: Ns, name: &str) {
        match (ns, name) {
            (Ns::Word | Ns::Math, "t") => self.texts = self.texts.saturating_sub(1),
            (Ns::Word | Ns::Math, "r") => self.runs = self.runs.saturating_sub(1),
            (Ns::Word, "p") => self.out.push(if self.cells > 0 { ' ' } else { '\n' }),
            (Ns::Word, "tc") => {
                self.cells = self.cells.saturating_sub(1);
                let kept = self.out.trim_end_matches(' ').len();
                self.out.truncate(kept);
                self.out.push('\t');
            }
            (Ns::Word, "tr") => {
                if self.out.ends_with('\t') {
                    self.out.pop();
                }
                self.out.push('\n');
            }
            (Ns::Word, "tbl") if !self.out.ends_with('\n') => {
                self.out.push('\n');
            }
            _ => {}
        }
    }
}

/// The text of `word/document.xml` before it is tidied.
fn document_text(xml: &str) -> Result<String, String> {
    let mut reader = reader(xml);
    let mut depth = 0usize;
    let mut root = false;
    // The depth at which the body was opened (only its content is text), and
    // whether a body has been seen.
    let mut body: Option<usize> = None;
    let mut body_seen = false;
    // The depth at which a left-out element was opened.
    let mut skip: Option<usize> = None;
    let mut text = Text {
        out: String::new(),
        cells: 0,
        texts: 0,
        runs: 0,
        fields: Vec::new(),
    };
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|_| DOCX_DAMAGED)?;
        let ns = classify(&resolved)?;
        match event {
            Event::DocType(_) => return Err(DOCX_DAMAGED.into()),
            Event::Start(element) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(DOCX_DAMAGED.into());
                }
                let local = element.local_name();
                let name: &str = local.as_ref();
                if depth == 1 {
                    // Exactly one root, and it is the Word document.
                    if root || ns != Ns::Word || name != "document" {
                        return Err(DOCX_DAMAGED.into());
                    }
                    root = true;
                    continue;
                }
                if skip.is_some() {
                    continue;
                }
                if body.is_none() {
                    // Only the content of the one `body` of the document.
                    if depth == 2 && ns == Ns::Word && name == "body" {
                        if body_seen {
                            return Err(DOCX_DAMAGED.into());
                        }
                        body_seen = true;
                        body = Some(depth);
                    } else {
                        skip = Some(depth);
                    }
                    continue;
                }
                if skipped(ns, name) {
                    skip = Some(depth);
                    continue;
                }
                text.open(ns, name, reader.resolver(), &element, false)?;
            }
            Event::Empty(element) => {
                if depth == 0 || depth + 1 > MAX_XML_DEPTH {
                    return Err(DOCX_DAMAGED.into());
                }
                let local = element.local_name();
                let name: &str = local.as_ref();
                if skip.is_none() && body.is_some() && !skipped(ns, name) {
                    text.open(ns, name, reader.resolver(), &element, true)?;
                }
            }
            Event::End(element) => {
                let local = element.local_name();
                if skip == Some(depth) {
                    skip = None;
                } else if skip.is_none() {
                    if body == Some(depth) {
                        body = None;
                    } else if body.is_some() {
                        text.close(ns, local.as_ref());
                    }
                }
                depth = depth.checked_sub(1).ok_or(DOCX_DAMAGED)?;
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
            // CDATA (which Word does not write), comments, processing
            // instructions and the declaration carry no text of the document.
            _ => {}
        }
    }
    if !root || depth != 0 {
        return Err(DOCX_DAMAGED.into());
    }
    Ok(text.out)
}

/// Small Word packages for the tests of this crate.
#[cfg(test)]
pub(crate) mod samples {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    pub(crate) const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

    /// `word/document.xml` around the given body.
    pub(crate) fn document(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:o="urn:schemas-microsoft-com:office:office" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>{body}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#
        )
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

    /// A standard package with the given body, with the parts a Word
    /// document has beside it.
    pub(crate) fn docx(body: &str, method: CompressionMethod) -> Vec<u8> {
        let document = document(body);
        package(
            &[
                ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
                ("_rels/.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#.as_bytes()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/secret" TargetMode="External"/></Relationships>"#.as_bytes()),
                ("word/comments.xml", "<w:comments><w:comment><w:p><w:r><w:t>메모 내용</w:t></w:r></w:p></w:comment></w:comments>".as_bytes()),
                ("docProps/core.xml", "<cp:coreProperties><dc:creator>author name</dc:creator></cp:coreProperties>".as_bytes()),
                ("word/media/image1.png", &b"\x89PNG\r\n\x1a\nnot really"[..]),
            ],
            method,
        )
    }

    /// One paragraph of one run.
    pub(crate) fn paragraph(text: &str) -> String {
        format!("<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>")
    }
}

#[cfg(test)]
mod tests {
    use super::samples::{docx, package, paragraph, CONTENT_TYPES};
    use super::*;
    use std::io::Cursor;
    use zip::{CompressionMethod, ZipArchive};

    fn read_part(
        archive: &mut ZipArchive<Cursor<&[u8]>>,
        name: &str,
        max: u64,
    ) -> Result<String, String> {
        office_package::read_part(archive, name, max).map_err(error)
    }

    fn both(body: &str) -> String {
        let stored = extract_text(&docx(body, CompressionMethod::Stored)).unwrap();
        let deflated = extract_text(&docx(body, CompressionMethod::Deflated)).unwrap();
        assert_eq!(stored, deflated);
        stored
    }

    fn refused(body: &str) -> String {
        extract_text(&docx(body, CompressionMethod::Deflated)).unwrap_err()
    }

    #[test]
    fn docx_paragraphs_runs_tabs_and_breaks_become_lines_of_plain_text() {
        let body = concat!(
            "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\" w:pos=\"720\"/></w:tabs></w:pPr>",
            "<w:r><w:rPr><w:b/></w:rPr><w:t>첫 </w:t></w:r><w:r><w:t>문단</w:t></w:r>",
            "<w:r><w:tab/><w:t>탭 뒤</w:t><w:br/><w:t xml:space=\"preserve\">줄 바꿈 </w:t></w:r></w:p>",
            "<w:p/><w:p/><w:p/>",
            "<w:p><w:hyperlink r:id=\"rId9\"><w:r><w:t>링크 글</w:t></w:r></w:hyperlink>",
            "<w:r><w:noBreakHyphen/><w:t>끝 😀 &lt;b&gt;굵게&lt;/b&gt; &amp; &#xAC00;&#44032;</w:t></w:r></w:p>",
        );
        assert_eq!(
            both(body),
            "첫 문단\t탭 뒤\n줄 바꿈\n\n링크 글-끝 😀 <b>굵게</b> & 가가"
        );
    }

    #[test]
    fn docx_table_cells_are_tab_separated_and_rows_are_lines() {
        let row = |a: &str, b: &str| {
            format!(
                "<w:tr><w:tc><w:p><w:r><w:t>{a}</w:t></w:r></w:p></w:tc>\
                 <w:tc><w:p><w:r><w:t>{b}</w:t></w:r></w:p><w:p><w:r><w:t>둘째 줄</w:t></w:r></w:p></w:tc></w:tr>"
            )
        };
        let body = format!(
            "{}<w:tbl><w:tblPr/>{}{}</w:tbl>{}",
            paragraph("앞"),
            row("이름", "값"),
            row("가", "나"),
            paragraph("뒤")
        );
        assert_eq!(both(&body), "앞\n이름\t값 둘째 줄\n가\t나 둘째 줄\n뒤");
    }

    #[test]
    fn docx_deletions_fields_drawings_and_fallbacks_are_left_out() {
        let body = concat!(
            "<w:p><w:r><w:t>남는 글</w:t></w:r>",
            "<w:del w:id=\"1\"><w:r><w:delText>지운 글</w:delText></w:r></w:del>",
            "<w:ins w:id=\"2\"><w:r><w:t> 넣은 글</w:t></w:r></w:ins>",
            "<w:moveFrom><w:r><w:t>옮기기 전</w:t></w:r></w:moveFrom></w:p>",
            "<w:p><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText> HYPERLINK \"https://example.com\" </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>필드 결과</w:t></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:p>",
            "<w:p><w:r><w:drawing><wp:inline><a:graphic><a:t>그림 글</a:t></a:graphic></wp:inline></w:drawing></w:r>",
            "<w:r><w:object><o:OLEObject r:id=\"rId5\"/></w:object></w:r>",
            "<mc:AlternateContent><mc:Choice Requires=\"wps\"><w:r><w:t>선택</w:t></w:r></mc:Choice>",
            "<mc:Fallback><w:r><w:t>대체</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p>",
        );
        let text = both(body);
        assert_eq!(text, "남는 글 넣은 글\n필드 결과\n선택");
        // Nothing of the other parts of the package is read.
        for absent in ["메모 내용", "author name", "example.com", "PNG"] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn docx_alternate_prefixes_strict_namespaces_and_foreign_names() {
        let types = r#"<ct:Types xmlns:ct="http://schemas.openxmlformats.org/package/2006/content-types"><ct:Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></ct:Types>"#;
        let document = concat!(
            r#"<x:document xmlns:x="http://purl.oclc.org/ooxml/wordprocessingml/main" xmlns:k="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:q="urn:other">"#,
            r#"<x:background><x:p><x:r><x:t>바깥</x:t></x:r></x:p></x:background><x:body>"#,
            r#"<q:p><q:r><q:t>남의 글</q:t></q:r></q:p>"#,
            r#"<x:p><x:r><x:t>본문</x:t></x:r><x:r><x:fldChar x:fldCharType="begin"/></x:r>"#,
            r#"<x:r><x:instrText>지침</x:instrText></x:r><x:r><x:fldChar x:fldCharType="separate"/></x:r>"#,
            r#"<x:r><x:t>결과</x:t></x:r><x:r><x:fldChar x:fldCharType="end"/></x:r>"#,
            r#"<k:AlternateContent><k:Choice Requires="x"><x:r><x:t>선택</x:t></x:r></k:Choice>"#,
            r#"<k:Fallback><x:r><x:t>대체</x:t></x:r></k:Fallback></k:AlternateContent>"#,
            r#"<x:del><x:r><x:delText>삭제</x:delText></x:r></x:del></x:p></x:body></x:document>"#,
        );
        let bytes = package(
            &[
                ("[Content_Types].xml", types.as_bytes()),
                ("word/document.xml", document.as_bytes()),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap(), "본문결과선택");
        // A second root, or a malformed trailer of the manifest, is refused.
        let two_roots = format!("{document}{document}");
        let bytes = package(
            &[
                ("[Content_Types].xml", types.as_bytes()),
                ("word/document.xml", two_roots.as_bytes()),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), DOCX_DAMAGED);
        let trailing = format!("{}<broken", types.replace("</ct:Types>", "")) + "</ct:Types>";
        let bytes = package(
            &[
                ("[Content_Types].xml", trailing.as_bytes()),
                ("word/document.xml", document.as_bytes()),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), DOCX_DAMAGED);
    }

    #[test]
    fn docx_control_and_direction_characters_are_dropped() {
        assert_eq!(both(&paragraph("a&#x7;b\u{202e}c\td")), "abc\td");
    }

    #[test]
    fn docx_with_a_dtd_an_unknown_entity_or_bad_xml_is_refused() {
        let dtd_document = format!(
            "<?xml version=\"1.0\"?><!DOCTYPE w:document [<!ENTITY x \"boom\">]>{}",
            samples::document(&paragraph("&x;")).split_once("?>").unwrap().1
        );
        let package_with = |document: &str| {
            package(
                &[
                    ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
                    ("word/document.xml", document.as_bytes()),
                ],
                CompressionMethod::Deflated,
            )
        };
        assert_eq!(
            extract_text(&package_with(&dtd_document)).unwrap_err(),
            DOCX_DAMAGED
        );
        assert_eq!(refused(&paragraph("&nbsp;")), DOCX_DAMAGED);
        assert_eq!(refused(&paragraph("&#0;")), DOCX_DAMAGED);
        assert_eq!(refused("<w:p><w:r><w:t>열림</w:r></w:p>"), DOCX_DAMAGED);
        assert_eq!(refused("<w:p>"), DOCX_DAMAGED);
        // Another root than w:document.
        assert_eq!(
            extract_text(&package_with("<html><body>글</body></html>")).unwrap_err(),
            DOCX_DAMAGED
        );
        // Not UTF-8.
        assert_eq!(
            extract_text(&package(
                &[
                    ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
                    ("word/document.xml", &b"\xff\xfe<\x00w\x00"[..]),
                ],
                CompressionMethod::Stored,
            ))
            .unwrap_err(),
            DOCX_DAMAGED
        );
    }

    #[test]
    fn docx_without_text_or_with_too_deep_xml_is_refused() {
        assert_eq!(refused(""), DOCX_EMPTY);
        assert_eq!(refused("<w:p><w:r><w:t>  </w:t></w:r></w:p>"), DOCX_EMPTY);
        let deep = format!(
            "{}{}",
            "<w:sdt>".repeat(MAX_XML_DEPTH),
            "</w:sdt>".repeat(MAX_XML_DEPTH)
        );
        assert_eq!(refused(&deep), DOCX_DAMAGED);
        let fine = format!(
            "{}{}{}",
            "<w:sdt>".repeat(MAX_XML_DEPTH - 10),
            paragraph("깊은 글"),
            "</w:sdt>".repeat(MAX_XML_DEPTH - 10)
        );
        assert_eq!(both(&fine), "깊은 글");
    }

    #[test]
    fn docx_text_over_its_bound_is_refused_not_cut() {
        let exact = paragraph(&"가".repeat(MAX_TEXT_CHARS));
        assert_eq!(both(&exact).chars().count(), MAX_TEXT_CHARS);
        let over = paragraph(&"가".repeat(MAX_TEXT_CHARS + 1));
        assert_eq!(refused(&over), DOCX_TEXT_TOO_LONG);
    }

    #[test]
    fn docx_package_must_be_a_standard_word_document() {
        let document = samples::document(&paragraph("글"));
        let macro_types = CONTENT_TYPES.replace(
            "document.main+xml",
            "document.macroEnabled.main+xml",
        );
        let template_types =
            CONTENT_TYPES.replace("document.main+xml", "template.main+xml");
        for (types, name) in [
            (macro_types.as_str(), "word/document.xml"),
            (template_types.as_str(), "word/document.xml"),
            // The main part under another name is not read.
            (CONTENT_TYPES, "word/document2.xml"),
            (CONTENT_TYPES, "Word/Document.xml"),
        ] {
            let bytes = package(
                &[("[Content_Types].xml", types.as_bytes()), (name, document.as_bytes())],
                CompressionMethod::Deflated,
            );
            assert_eq!(extract_text(&bytes).unwrap_err(), DOCX_DAMAGED, "{name}");
        }
        // No content types at all.
        let bytes = package(
            &[("word/document.xml", document.as_bytes())],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), DOCX_DAMAGED);
        // A DTD in the content types.
        let bytes = package(
            &[
                (
                    "[Content_Types].xml",
                    format!("<!DOCTYPE Types []>{CONTENT_TYPES}").as_bytes(),
                ),
                ("word/document.xml", document.as_bytes()),
            ],
            CompressionMethod::Deflated,
        );
        assert_eq!(extract_text(&bytes).unwrap_err(), DOCX_DAMAGED);
    }

    #[test]
    fn docx_archive_damage_and_bounds_are_refused() {
        let good = docx(&paragraph("글"), CompressionMethod::Deflated);
        assert_eq!(extract_text(&good).unwrap(), "글");
        for bad in [
            Vec::new(),
            b"PK".to_vec(),
            b"PK\x03\x04".to_vec(),
            b"%PDF-1.7".to_vec(),
            // An old binary Word document.
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1".to_vec(),
            good[..good.len() / 2].to_vec(),
        ] {
            assert_eq!(extract_text(&bad).unwrap_err(), DOCX_DAMAGED, "{bad:?}");
        }
        // A changed byte of the compressed document fails its checksum or
        // its decompression.
        let stored = docx(&paragraph("체크섬 확인용 글"), CompressionMethod::Stored);
        let at = stored
            .windows("체크섬".len())
            .position(|window| window == "체크섬".as_bytes())
            .unwrap();
        let mut flipped = stored.clone();
        flipped[at] ^= 0x01;
        assert_eq!(extract_text(&flipped).unwrap_err(), DOCX_DAMAGED);

        let mut big = good.clone();
        big.resize(MAX_DOCX_BYTES + 1, 0);
        assert_eq!(extract_text(&big).unwrap_err(), DOCX_TOO_LARGE);

        // Too many entries.
        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| format!("x/{i}")).collect();
        let mut parts: Vec<(&str, &[u8])> = vec![
            ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
        ];
        parts.extend(names.iter().map(|name| (name.as_str(), &b""[..])));
        let many = package(&parts, CompressionMethod::Stored);
        assert_eq!(extract_text(&many).unwrap_err(), DOCX_DAMAGED);

        // A long entry name.
        let long = "a".repeat(MAX_ENTRY_NAME_BYTES + 1);
        let named = package(
            &[
                ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
                (long.as_str(), &b"x"[..]),
                ("word/document.xml", samples::document(&paragraph("글")).as_bytes()),
            ],
            CompressionMethod::Stored,
        );
        assert_eq!(extract_text(&named).unwrap_err(), DOCX_DAMAGED);
    }

    #[test]
    fn docx_decompressed_size_is_bounded_by_what_is_really_read() {
        // A part that inflates far past its bound from a few bytes.
        let filler = vec![b' '; 200_000];
        let bytes = package(&[("word/document.xml", &filler[..])], CompressionMethod::Deflated);
        assert!(bytes.len() < 2_000);
        let mut archive = ZipArchive::new(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(
            read_part(&mut archive, DOCUMENT, 1_000).unwrap_err(),
            DOCX_CONTENT_TOO_LARGE
        );
        assert_eq!(read_part(&mut archive, DOCUMENT, 200_000).unwrap().len(), 200_000);

        // A size the entry understates is caught by what is really read:
        // the declared size in the central directory is made smaller.
        let stored = package(&[("word/document.xml", &filler[..])], CompressionMethod::Stored);
        let central = stored
            .windows(4)
            .rposition(|window| window == b"PK\x01\x02")
            .unwrap();
        let mut lying = stored.clone();
        lying[central + 24..central + 28].copy_from_slice(&500u32.to_le_bytes());
        if let Ok(mut archive) = ZipArchive::new(Cursor::new(&lying[..])) {
            let result = read_part(&mut archive, DOCUMENT, 1_000);
            assert!(
                matches!(
                    result.as_ref().map_err(String::as_str),
                    Err(DOCX_CONTENT_TOO_LARGE) | Err(DOCX_DAMAGED)
                ),
                "{result:?}"
            );
        }
    }

    #[test]
    fn docx_names_and_previews() {
        assert!(is_docx_name("보고서.docx"));
        assert!(is_docx_name("A.DOCX"));
        for name in ["a.doc", "a.docm", "a.dotx", ".docx", "docx", "a.docx.txt", "a.xlsx"] {
            assert!(!is_docx_name(name), "{name}");
        }
        assert_eq!(preview("  첫 줄\n\t둘째   줄 "), "첫 줄 둘째 줄");
        assert_eq!(preview(&"가".repeat(200)).chars().count(), PREVIEW_CHARS);
        let first = "가".repeat(PREVIEW_CHARS);
        assert_eq!(preview(&format!("{first} 다음")), first);
    }
}
