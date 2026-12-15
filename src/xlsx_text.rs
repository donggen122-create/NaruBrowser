//! The cell values of an Excel workbook (`.xlsx`) the user attaches to a
//! message of the new agent runtime, as plain UTF-8 text.
//!
//! As Microsoft Learn's "Working with sheets" describes, the sheets are those
//! of the `sheets` list of `xl/workbook.xml`, in its order (not by `sheetId`
//! or by entry name), each found through its relationship in
//! `xl/_rels/workbook.xml.rels`; the values are those of the cells of the
//! rows of `sheetData`, a shared string by its zero-based index in the
//! shared string table. A number whose cell style is a plain date or time
//! format of the workbook's internal styles (see `dates`) is shown as that
//! date or time. Each sheet begins with a line `[시트 N: 이름]`, N its
//! position in the list; each row with a value is a line of its cells
//! `A1: 값`, separated by tabs, so that sparse cells keep their place without
//! filling a grid.
//!
//! The value is the one the cell stores: shared and inline strings (rich
//! text runs joined, phonetic guides left out), numbers as written (only a
//! clear date or time format is applied; an amount or any other format keeps
//! the number), booleans as `TRUE`/`FALSE`, ISO dates, error values and the
//! cached result of a formula. A formula's text is never read or evaluated;
//! one without a cached result is left out.
//!
//! Only `[Content_Types].xml` (the main part must be a standard workbook,
//! not a template or a macro-enabled one), the workbook, its relationships,
//! the shared strings and the visible worksheets it lists are opened. A
//! worksheet must be an internal part of the worksheet content type, listed
//! once. Hidden and very hidden sheets, hidden rows and hidden columns, chart
//! and macro sheets, comments, notes, headers, defined names, properties,
//! external links, embedded objects and macros are never read. A DTD or an
//! entity other than the five XML ones refuses the file.
//!
//! Every input is bounded: the archive, its number of entries and the length
//! of their names, the number of sheets, shared strings and cells, the bytes
//! actually decompressed of each part and of all of them together, the depth
//! of the XML and the length of the text. This module performs no file I/O.

use crate::office_package::{self, reader, tidy, Package, PackageError};
use crate::page_context::excluded_control;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, ResolveResult};
use std::collections::{HashMap, HashSet};

mod dates;

/// Most bytes of a `.xlsx` (the bound of any staged upload).
pub const MAX_XLSX_BYTES: usize = crate::file_attach::MAX_STAGED_BYTES;
/// Most sheets the workbook may list.
pub const MAX_SHEETS: usize = 1_000;
/// Most bytes `xl/workbook.xml` or its relationships may decompress to.
pub const MAX_WORKBOOK_BYTES: u64 = 4 * 1024 * 1024;
/// Most bytes the shared strings or one worksheet may decompress to.
pub const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
/// Most bytes all the parts read may decompress to together.
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Most entries of the shared string table.
pub const MAX_SHARED_STRINGS: usize = 1_000_000;
/// Most cells of all the sheets read, with a value or not.
pub const MAX_CELLS: usize = 4_000_000;
/// Most hidden column ranges of one sheet.
pub const MAX_COLUMN_RANGES: usize = 16_384;
/// Most characters of the text that is kept.
pub const MAX_TEXT_CHARS: usize = 1_000_000;
/// Most characters of the preview a chip shows.
pub const PREVIEW_CHARS: usize = 80;
/// The last row and column of a sheet (`XFD1048576`).
const MAX_ROW: u32 = 1_048_576;
const MAX_COLUMN: u32 = 16_384;

pub const XLSX_TOO_LARGE: &str = "Excel 통합 문서는 32MB까지 첨부할 수 있습니다.";
pub const XLSX_DAMAGED: &str =
    "Excel 통합 문서(.xlsx)를 읽을 수 없습니다. 손상되었거나 표준 Excel 통합 문서가 아닙니다.";
pub const XLSX_SHEETS_INVALID: &str = "Excel 통합 문서의 시트 목록이 올바르지 않아 읽을 수 없습니다. 없거나 중복되었거나 외부를 가리키는 시트가 있습니다.";
pub const XLSX_TOO_MANY_SHEETS: &str =
    "Excel 통합 문서의 시트가 1,000개를 넘어 첨부할 수 없습니다.";
pub const XLSX_CONTENT_TOO_LARGE: &str = "Excel 통합 문서의 내용이 너무 커서 첨부할 수 없습니다.";
pub const XLSX_TEXT_TOO_LONG: &str =
    "Excel 통합 문서의 글이 1,000,000자를 넘어 첨부할 수 없습니다.";
pub const XLSX_EMPTY: &str = "Excel 통합 문서에 읽을 수 있는 셀 값이 없습니다.";

const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const MAIN_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
const WORKSHEET_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
const SHARED_STRINGS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml";
/// The bases of relationship types: transitional, strict, Microsoft's.
const RELATIONSHIP_BASES: [&str; 3] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/",
    "http://schemas.microsoft.com/office/2006/relationships/",
];
/// Sheets of the list that hold no cells to read: they are passed over.
const OTHER_SHEETS: [&str; 4] = [
    "chartsheet",
    "dialogsheet",
    "xlMacrosheet",
    "xlIntlMacrosheet",
];

/// Whether a cleaned file name ([`crate::file_attach::decode_name`]) is the
/// name of a `.xlsx`.
pub fn is_xlsx_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && extension.eq_ignore_ascii_case("xlsx"),
        None => false,
    }
}

/// The plain text of a `.xlsx`: each visible sheet with a value under a line
/// `[시트 N: 이름]`, each row with a value on a line of `A1: 값` cells
/// separated by tabs, sheets apart by an empty line. A refusal is a Korean
/// sentence for the chip.
pub fn extract_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_XLSX_BYTES {
        return Err(XLSX_TOO_LARGE.into());
    }
    let mut package = Package::open(bytes, MAX_TOTAL_BYTES).map_err(error)?;
    let types = package.content_types().map_err(error)?;
    if types.override_of("/xl/workbook.xml").map_err(error)? != Some(MAIN_CONTENT_TYPE) {
        return Err(XLSX_DAMAGED.into());
    }
    let workbook = package.read(WORKBOOK, MAX_WORKBOOK_BYTES).map_err(error)?;
    let (sheets, date1904) = workbook_sheets(&workbook)?;
    drop(workbook);
    if !package.has(WORKBOOK_RELS) {
        return Err(XLSX_SHEETS_INVALID.into());
    }
    let rels = package
        .read(WORKBOOK_RELS, MAX_WORKBOOK_BYTES)
        .map_err(error)?;
    let rels = relationships(&rels)?;

    // Every listed sheet is resolved before any is read.
    let mut parts_seen = HashSet::new();
    let mut names_seen = HashSet::new();
    let mut parts = Vec::with_capacity(sheets.len());
    for sheet in &sheets {
        let rel = rels.get(&sheet.id).ok_or(XLSX_SHEETS_INVALID)?;
        let part = (!rel.external)
            .then(|| resolve(&rel.target))
            .flatten()
            .ok_or(XLSX_SHEETS_INVALID)?;
        if sheet.name.trim().is_empty()
            || !names_seen.insert(sheet.name.to_lowercase())
            || !parts_seen.insert(part.to_ascii_lowercase())
        {
            return Err(XLSX_SHEETS_INVALID.into());
        }
        let kind = relationship_kind(&rel.kind);
        if kind.is_some_and(|kind| OTHER_SHEETS.contains(&kind)) {
            parts.push(None);
            continue;
        }
        let worksheet = kind == Some("worksheet")
            && !rel.kind.starts_with(RELATIONSHIP_BASES[2])
            && types.type_of(&format!("/{part}")).map_err(error)? == Some(WORKSHEET_CONTENT_TYPE)
            && package.has(&part);
        if !worksheet {
            return Err(XLSX_SHEETS_INVALID.into());
        }
        parts.push((!sheet.hidden).then_some(part));
    }

    // The one shared string table, if the workbook has one.
    let mut shared_part = None;
    for rel in rels.values() {
        if !SHARED_STRINGS_RELATIONSHIP.contains(&rel.kind.as_str()) {
            continue;
        }
        let part = (!rel.external && shared_part.is_none())
            .then(|| resolve(&rel.target))
            .flatten()
            .ok_or(XLSX_DAMAGED)?;
        if types.type_of(&format!("/{part}")).map_err(error)? != Some(SHARED_STRINGS_CONTENT_TYPE)
            || !package.has(&part)
        {
            return Err(XLSX_DAMAGED.into());
        }
        shared_part = Some(part);
    }
    // The one internal styles part, if it is unambiguous and typed as styles:
    // otherwise (or if it is unreadable) numbers stay numbers.
    let mut styles_part = None;
    let mut styles_count = 0usize;
    for rel in rels.values() {
        if !rel.external && STYLES_RELATIONSHIP.contains(&rel.kind.as_str()) {
            styles_count += 1;
            styles_part = resolve(&rel.target);
        }
    }
    drop(rels);
    let formats = match styles_part {
        Some(part)
            if styles_count == 1
                && parts.iter().any(Option::is_some)
                && package.has(&part)
                && types.type_of(&format!("/{part}")).ok().flatten() == Some(STYLES_CONTENT_TYPE) =>
        {
            dates::Formats::load(&mut package, &part, date1904, MAX_WORKBOOK_BYTES)
        }
        _ => dates::Formats::none(date1904),
    };
    let shared = match shared_part {
        Some(part) if parts.iter().any(Option::is_some) => {
            let xml = package.read(&part, MAX_PART_BYTES).map_err(error)?;
            shared_strings(&xml)?
        }
        _ => Vec::new(),
    };

    let mut cells = 0usize;
    let mut out = String::new();
    for (index, (sheet, part)) in sheets.iter().zip(&parts).enumerate() {
        let Some(part) = part else {
            continue;
        };
        let xml = package.read(part, MAX_PART_BYTES).map_err(error)?;
        let rows = sheet_rows(&xml, &shared, &formats, &mut cells)?;
        drop(xml);
        let text = tidy(&rows);
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let name = tidy(&sheet.name)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        out.push_str(&format!("[시트 {}: {name}]\n", index + 1));
        out.push_str(&text);
        if out.len() > MAX_TEXT_CHARS * 4 {
            return Err(XLSX_TEXT_TOO_LONG.into());
        }
    }
    if out.is_empty() {
        return Err(XLSX_EMPTY.into());
    }
    if out.chars().count() > MAX_TEXT_CHARS {
        return Err(XLSX_TEXT_TOO_LONG.into());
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
        PackageError::Damaged => XLSX_DAMAGED,
        PackageError::TooLarge => XLSX_CONTENT_TOO_LARGE,
    }
    .into()
}

const STYLES_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml";
const STYLES_RELATIONSHIP: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/styles",
];

const SHARED_STRINGS_RELATIONSHIP: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/sharedStrings",
];

/// The last segment of a relationship type of a known base.
fn relationship_kind(kind: &str) -> Option<&str> {
    RELATIONSHIP_BASES
        .iter()
        .find_map(|base| kind.strip_prefix(base))
}

/// The entry name of an internal target of the workbook's relationships:
/// relative to `xl/`, or absolute from the package root, `.` and `..`
/// resolved. Nothing that leaves the package, is empty between slashes or
/// is written with other characters than letters, digits, `-`, `_` and `.`
/// (no escapes, schemes, backslashes or drive letters) is a part.
fn resolve(target: &str) -> Option<String> {
    let (mut segments, path) = match target.strip_prefix('/') {
        Some(path) => (Vec::new(), path),
        None => (vec!["xl"], target),
    };
    if path.is_empty() || path.len() > office_package::MAX_ENTRY_NAME_BYTES {
        return None;
    }
    for segment in path.split('/') {
        match segment {
            "" => return None,
            "." => {}
            ".." => {
                segments.pop()?;
            }
            _ if segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) =>
            {
                segments.push(segment)
            }
            _ => return None,
        }
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

const NS_SPREADSHEET: [&str; 2] = [
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];
const NS_RELATIONSHIP_ID: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
const NS_PACKAGE_RELATIONSHIPS: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships";

/// The vocabulary of a name, by its namespace and not by its prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    /// SpreadsheetML.
    Sml,
    /// Relationship ids (`r:id`).
    RelId,
    /// A relationships part.
    Rels,
    Other,
}

fn classify(resolved: &ResolveResult<'_>) -> Result<Ns, String> {
    Ok(match office_package::namespace(resolved).map_err(error)? {
        Some(uri) if NS_SPREADSHEET.contains(&uri) => Ns::Sml,
        Some(uri) if NS_RELATIONSHIP_ID.contains(&uri) => Ns::RelId,
        Some(NS_PACKAGE_RELATIONSHIPS) => Ns::Rels,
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
    /// A SpreadsheetML element of this name.
    fn is(&self, name: &str) -> bool {
        self.ns == Ns::Sml && self.name == name
    }

    /// An unqualified attribute, its references resolved.
    fn raw(&self, name: &str) -> Result<Option<String>, String> {
        office_package::attribute(self.start, name).map_err(error)
    }

    /// An attribute of a vocabulary, whatever prefix it is written with.
    fn get(&self, ns: Ns, name: &str) -> Result<Option<String>, String> {
        for attribute in self.start.attributes() {
            let attribute = attribute.map_err(|_| XLSX_DAMAGED)?;
            let (resolved, local) = self.resolver.resolve_attribute(attribute.key);
            if classify(&resolved)? == ns && local.as_ref() == name {
                return office_package::attribute_value(&attribute)
                    .map(Some)
                    .map_err(error);
            }
        }
        Ok(None)
    }

    /// An unqualified boolean attribute, false when absent.
    fn flag(&self, name: &str) -> Result<bool, String> {
        match self.raw(name)?.as_deref() {
            None | Some("0" | "false") => Ok(false),
            Some("1" | "true") => Ok(true),
            Some(_) => Err(XLSX_DAMAGED.into()),
        }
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
        let (resolved, event) = reader.read_resolved_event().map_err(|_| XLSX_DAMAGED)?;
        let ns = classify(&resolved)?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::DocType(_) => return Err(XLSX_DAMAGED.into()),
            Event::Start(start) | Event::Empty(start) => {
                depth += 1;
                if depth > office_package::MAX_XML_DEPTH {
                    return Err(XLSX_DAMAGED.into());
                }
                let local = start.local_name();
                let name: &str = local.as_ref();
                if depth == 1 {
                    if rooted || (ns, name) != root {
                        return Err(XLSX_DAMAGED.into());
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
                depth = depth.checked_sub(1).ok_or(XLSX_DAMAGED)?;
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
        return Err(XLSX_DAMAGED.into());
    }
    Ok(())
}

struct Sheet {
    name: String,
    /// Its relationship id.
    id: String,
    /// `hidden` or `veryHidden`.
    hidden: bool,
}

/// The sheets of the one `sheets` list of `xl/workbook.xml`, in its order,
/// and whether its dates count from 1904 (`workbookPr/@date1904`).
fn workbook_sheets(xml: &str) -> Result<(Vec<Sheet>, bool), String> {
    let mut sheets = Vec::new();
    let mut lists = 0usize;
    let mut in_list = false;
    let mut date1904 = false;
    walk(xml, (Ns::Sml, "workbook"), |step| {
        match step {
            Step::Open(e) if e.depth == 2 && e.is("workbookPr") => {
                date1904 = e.flag("date1904")?;
            }
            Step::Open(e) if e.depth == 2 && e.is("sheets") => {
                lists += 1;
                in_list = true;
            }
            Step::Open(e) if in_list && e.depth == 3 && e.is("sheet") => {
                if sheets.len() == MAX_SHEETS {
                    return Err(XLSX_TOO_MANY_SHEETS.into());
                }
                let hidden = match e.raw("state")?.as_deref() {
                    None | Some("visible") => false,
                    Some("hidden" | "veryHidden") => true,
                    Some(_) => return Err(XLSX_DAMAGED.into()),
                };
                sheets.push(Sheet {
                    name: e.raw("name")?.unwrap_or_default(),
                    id: e.get(Ns::RelId, "id")?.ok_or(XLSX_SHEETS_INVALID)?,
                    hidden,
                });
            }
            Step::Close(_, _, 2) => in_list = false,
            _ => {}
        }
        Ok(())
    })?;
    if lists != 1 || sheets.is_empty() {
        return Err(XLSX_SHEETS_INVALID.into());
    }
    Ok((sheets, date1904))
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
            if e.depth == 2 && e.ns == Ns::Rels && e.name == "Relationship" {
                let id = e.raw("Id")?.ok_or(XLSX_DAMAGED)?;
                let rel = Relationship {
                    kind: e.raw("Type")?.unwrap_or_default(),
                    target: e.raw("Target")?.unwrap_or_default(),
                    external: e.raw("TargetMode")?.is_some_and(|mode| mode != "Internal"),
                };
                if rels.insert(id, rel).is_some() {
                    return Err(XLSX_SHEETS_INVALID.into());
                }
            }
        }
        Ok(())
    })?;
    Ok(rels)
}

/// The text of a string item (`si`, `is`): its `t`, plain or of rich text
/// runs, without the phonetic guides (`rPh`).
#[derive(Default)]
struct StringItem {
    text: String,
    /// Open `t`.
    texts: usize,
    /// The depth at which a phonetic guide was opened.
    phonetic: Option<usize>,
}

impl StringItem {
    fn open(&mut self, ns: Ns, name: &str, depth: usize) {
        if self.phonetic.is_some() || ns != Ns::Sml {
            return;
        }
        match name {
            "rPh" => self.phonetic = Some(depth),
            "t" => self.texts += 1,
            _ => {}
        }
    }

    fn close(&mut self, ns: Ns, name: &str, depth: usize) {
        if self.phonetic.is_some() {
            if self.phonetic == Some(depth) {
                self.phonetic = None;
            }
        } else if ns == Ns::Sml && name == "t" {
            self.texts = self.texts.saturating_sub(1);
        }
    }

    fn push(&mut self, text: &str) {
        if self.phonetic.is_none() && self.texts > 0 {
            self.text.push_str(text);
        }
    }
}

/// The shared string table, by zero-based index.
fn shared_strings(xml: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    let mut item: Option<StringItem> = None;
    walk(xml, (Ns::Sml, "sst"), |step| {
        match step {
            Step::Open(e) if e.depth == 2 && e.is("si") => {
                if strings.len() == MAX_SHARED_STRINGS {
                    return Err(XLSX_CONTENT_TOO_LARGE.into());
                }
                item = Some(StringItem::default());
            }
            Step::Open(e) => {
                if let Some(item) = item.as_mut() {
                    item.open(e.ns, e.name, e.depth);
                }
            }
            // Only `si` opens an item at this depth.
            Step::Close(_, _, 2) => {
                if let Some(done) = item.take() {
                    strings.push(unescape_xstring(&done.text));
                }
            }
            Step::Close(ns, name, depth) => {
                if let Some(item) = item.as_mut() {
                    item.close(ns, name, depth);
                }
            }
            Step::Text(text) => {
                if let Some(item) = item.as_mut() {
                    item.push(text);
                }
            }
        }
        Ok(())
    })?;
    Ok(strings)
}

/// A string as SpreadsheetML escapes it: `_xHHHH_` is the character of that
/// code (`_x005F_` a `_`); anything else is as written.
fn unescape_xstring(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let code = tail
            .get(2..6)
            .filter(|hex| {
                hex.bytes().all(|b| b.is_ascii_hexdigit()) && tail.as_bytes().get(6) == Some(&b'_')
            })
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32);
        match code {
            Some(c) => {
                out.push(c);
                rest = &tail[7..];
            }
            None => {
                out.push_str("_x");
                rest = &tail[2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A cell value on one line: line breaks and tabs become one space, other
/// control and direction override characters are dropped.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut broke = false;
    for c in text.chars() {
        if matches!(c, '\r' | '\n' | '\t') {
            if !broke {
                out.push(' ');
            }
            broke = true;
        } else if !excluded_control(c) {
            out.push(c);
            broke = false;
        }
    }
    out
}

/// A row or column number: digits without a leading zero.
fn number(text: &str) -> Option<u32> {
    (!text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The column and row of a cell reference (`B3`), within the sheet.
fn cell_ref(text: &str) -> Option<(u32, u32)> {
    let letters = text.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&letters) {
        return None;
    }
    let column = text
        .bytes()
        .take(letters)
        .fold(0u32, |column, b| column * 26 + u32::from(b - b'A' + 1));
    let row = number(&text[letters..])?;
    (column <= MAX_COLUMN && row <= MAX_ROW).then_some((column, row))
}

/// The letters of a column (1 is `A`, 27 is `AA`).
fn column_name(mut column: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        column -= 1;
        letters.push(b'A' + (column % 26) as u8);
        column /= 26;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

/// Sorted, disjoint ranges of hidden columns.
fn merge(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (min, max) in ranges {
        match merged.last_mut() {
            Some(last) if min <= last.1.saturating_add(1) => last.1 = last.1.max(max),
            _ => merged.push((min, max)),
        }
    }
    merged
}

fn hidden_column(ranges: &[(u32, u32)], column: u32) -> bool {
    let at = ranges.partition_point(|&(_, max)| max < column);
    ranges.get(at).is_some_and(|&(min, _)| min <= column)
}

struct Row {
    number: u32,
    hidden: bool,
    line: String,
    last_column: u32,
}

struct Cell {
    column: u32,
    /// `t`: empty for a number.
    kind: String,
    /// `s`: the index of its style, when it is a number.
    style: Option<usize>,
    /// The text of `v`, once it opened.
    value: Option<String>,
    in_value: bool,
    inline: Option<StringItem>,
    /// The depth of an open `is`.
    in_inline: Option<usize>,
}

/// The value a cell stores, as text, or `None` when it has none.
fn cell_value(
    cell: Cell,
    shared: &[String],
    formats: &dates::Formats,
) -> Result<Option<String>, String> {
    let value = cell.value.as_deref();
    let trimmed = value.map(str::trim).filter(|v| !v.is_empty());
    let text = match cell.kind.as_str() {
        "" | "n" => match trimmed {
            Some(v) => match v.parse::<f64>() {
                Ok(n) if n.is_finite() => Some(
                    formats
                        .show(cell.style, n)
                        .unwrap_or_else(|| v.to_owned()),
                ),
                _ => return Err(XLSX_DAMAGED.into()),
            },
            None => None,
        },
        "s" => match trimmed {
            Some(v) => {
                let index: usize = v.parse().map_err(|_| XLSX_DAMAGED)?;
                Some(shared.get(index).ok_or(XLSX_DAMAGED)?.clone())
            }
            None => None,
        },
        "b" => match trimmed {
            Some("1" | "true") => Some("TRUE".to_owned()),
            Some("0" | "false") => Some("FALSE".to_owned()),
            Some(_) => return Err(XLSX_DAMAGED.into()),
            None => None,
        },
        "d" | "e" => trimmed.map(str::to_owned),
        "str" => value.map(unescape_xstring),
        "inlineStr" => cell.inline.map(|item| unescape_xstring(&item.text)),
        _ => return Err(XLSX_DAMAGED.into()),
    };
    Ok(text
        .map(|text| one_line(&text))
        .filter(|text| !text.trim().is_empty()))
}

/// The rows of a worksheet with a value, each on a line, before they are
/// tidied. Only `cols` (for hidden columns) and `sheetData` are read.
fn sheet_rows(
    xml: &str,
    shared: &[String],
    formats: &dates::Formats,
    cells: &mut usize,
) -> Result<String, String> {
    let mut out = String::new();
    let mut hidden_columns: Vec<(u32, u32)> = Vec::new();
    let mut data_seen = false;
    let mut in_cols = false;
    let mut in_data = false;
    let mut last_row = 0u32;
    let mut row: Option<Row> = None;
    let mut cell: Option<Cell> = None;
    walk(xml, (Ns::Sml, "worksheet"), |step| {
        match step {
            Step::Open(e) => {
                if let Some(cell) = cell.as_mut() {
                    if cell.in_inline.is_some() {
                        if let Some(item) = cell.inline.as_mut() {
                            item.open(e.ns, e.name, e.depth);
                        }
                    } else if e.depth == 5 && e.is("v") {
                        if cell.value.is_some() {
                            return Err(XLSX_DAMAGED.into());
                        }
                        cell.value = Some(String::new());
                        cell.in_value = true;
                    } else if e.depth == 5 && e.is("is") {
                        if cell.inline.is_some() {
                            return Err(XLSX_DAMAGED.into());
                        }
                        cell.inline = Some(StringItem::default());
                        cell.in_inline = Some(e.depth);
                    }
                    return Ok(());
                }
                match e.depth {
                    2 if e.is("cols") || e.is("sheetData") => {
                        // Columns come before the data, and each only once.
                        if data_seen {
                            return Err(XLSX_DAMAGED.into());
                        }
                        if e.name == "cols" {
                            in_cols = true;
                        } else {
                            data_seen = true;
                            in_data = true;
                            hidden_columns = merge(std::mem::take(&mut hidden_columns));
                        }
                    }
                    3 if in_cols && e.is("col") => {
                        if !e.flag("hidden")? {
                            return Ok(());
                        }
                        let min = e.raw("min")?.as_deref().and_then(number);
                        let max = e.raw("max")?.as_deref().and_then(number);
                        let (Some(min), Some(max)) = (min, max) else {
                            return Err(XLSX_DAMAGED.into());
                        };
                        if min > max
                            || max > MAX_COLUMN
                            || hidden_columns.len() == MAX_COLUMN_RANGES
                        {
                            return Err(XLSX_DAMAGED.into());
                        }
                        hidden_columns.push((min, max));
                    }
                    3 if in_data && e.is("row") => {
                        let number = match e.raw("r")? {
                            Some(r) => number(&r).ok_or(XLSX_DAMAGED)?,
                            None => last_row + 1,
                        };
                        if number <= last_row || number > MAX_ROW {
                            return Err(XLSX_DAMAGED.into());
                        }
                        last_row = number;
                        row = Some(Row {
                            number,
                            hidden: e.flag("hidden")?,
                            line: String::new(),
                            last_column: 0,
                        });
                    }
                    4 if e.is("c") => {
                        let Some(row) = row.as_mut() else {
                            return Ok(());
                        };
                        *cells += 1;
                        if *cells > MAX_CELLS {
                            return Err(XLSX_CONTENT_TOO_LARGE.into());
                        }
                        let column = match e.raw("r")? {
                            Some(r) => match cell_ref(&r) {
                                Some((column, number)) if number == row.number => column,
                                _ => return Err(XLSX_DAMAGED.into()),
                            },
                            None => row.last_column + 1,
                        };
                        if column <= row.last_column || column > MAX_COLUMN {
                            return Err(XLSX_DAMAGED.into());
                        }
                        row.last_column = column;
                        cell = Some(Cell {
                            column,
                            kind: e.raw("t")?.unwrap_or_default(),
                            style: e.raw("s")?.and_then(|s| s.trim().parse().ok()),
                            value: None,
                            in_value: false,
                            inline: None,
                            in_inline: None,
                        });
                    }
                    _ => {}
                }
            }
            Step::Close(ns, name, depth) => {
                if let Some(open) = cell.as_mut() {
                    if let Some(at) = open.in_inline {
                        if depth == at {
                            open.in_inline = None;
                        } else if let Some(item) = open.inline.as_mut() {
                            item.close(ns, name, depth);
                        }
                    } else if depth == 5 {
                        open.in_value = false;
                    } else if depth == 4 {
                        let (Some(done), Some(row)) = (cell.take(), row.as_mut()) else {
                            return Ok(());
                        };
                        let column = done.column;
                        if row.hidden || hidden_column(&hidden_columns, column) {
                            return Ok(());
                        }
                        if let Some(value) = cell_value(done, shared, formats)? {
                            if !row.line.is_empty() {
                                row.line.push('\t');
                            }
                            row.line.push_str(&format!(
                                "{}{}: {value}",
                                column_name(column),
                                row.number
                            ));
                            if out.len() + row.line.len() > MAX_TEXT_CHARS * 4 {
                                return Err(XLSX_TEXT_TOO_LONG.into());
                            }
                        }
                    }
                    return Ok(());
                }
                match (depth, ns == Ns::Sml, name) {
                    (2, true, "cols") => in_cols = false,
                    (2, true, "sheetData") => in_data = false,
                    (3, true, "row") if in_data => {
                        if let Some(done) = row.take() {
                            if !done.line.is_empty() {
                                out.push_str(&done.line);
                                out.push('\n');
                            }
                        }
                    }
                    _ => {}
                }
            }
            Step::Text(text) => {
                if let Some(open) = cell.as_mut() {
                    if open.in_inline.is_some() {
                        if let Some(item) = open.inline.as_mut() {
                            item.push(text);
                        }
                    } else if open.in_value {
                        if let Some(value) = open.value.as_mut() {
                            value.push_str(text);
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docx_text::samples::package;
    use zip::CompressionMethod;

    const NS: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    const COMMENTS_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml";

    /// A worksheet of the given columns and rows, a header beside them.
    fn worksheet(cols: &str, rows: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet {NS}><dimension ref="A1"/>{cols}<sheetData>{rows}</sheetData><headerFooter><oddHeader>머리글</oddHeader></headerFooter></worksheet>"#
        )
    }

    /// A cell of an inline string.
    fn inline(r: &str, text: &str) -> String {
        format!(r#"<c r="{r}" t="inlineStr"><is><t>{text}</t></is></c>"#)
    }

    /// A worksheet of one row of one inline string at A1.
    fn one(text: &str) -> String {
        worksheet("", &format!(r#"<row r="1">{}</row>"#, inline("A1", text)))
    }

    fn rel(id: &str, kind: &str, target: &str) -> String {
        format!(
            r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="{target}"/>"#
        )
    }

    /// The parts of a workbook: the sheet list (`name`, the other attributes
    /// of `sheet`), the relationships, and parts with the content type of
    /// their `Override` (none when empty) — beside styles, comments, an
    /// external link, a hyperlink, properties and defined names.
    fn parts(
        sheets: &[(&str, &str)],
        rels: &str,
        extra: &[(&str, &str, String)],
    ) -> Vec<(String, String)> {
        let list: String = sheets
            .iter()
            .map(|(name, attributes)| format!(r#"<sheet name="{name}" {attributes}/>"#))
            .collect();
        let overrides: String = extra
            .iter()
            .filter(|(_, kind, _)| !kind.is_empty())
            .map(|(name, kind, _)| {
                format!(r#"<Override PartName="/{name}" ContentType="{kind}"/>"#)
            })
            .collect();
        let mut parts = vec![
            (
                "[Content_Types].xml".to_owned(),
                format!(
                    r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="{MAIN_CONTENT_TYPE}"/><Override PartName="/xl/comments1.xml" ContentType="{COMMENTS_TYPE}"/>{overrides}</Types>"#
                ),
            ),
            (
                WORKBOOK.to_owned(),
                format!(
                    r#"<?xml version="1.0"?><workbook {NS}><workbookPr/><sheets>{list}</sheets><definedNames><definedName name="비밀">'시트'!$A$1</definedName></definedNames></workbook>"#
                ),
            ),
            (
                WORKBOOK_RELS.to_owned(),
                format!(
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}{}<Relationship Id="rIdH" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/secret" TargetMode="External"/>{rels}</Relationships>"#,
                    rel("rIdS", "styles", "styles.xml"),
                    rel("rIdX", "externalLink", "externalLinks/externalLink1.xml"),
                ),
            ),
            ("xl/styles.xml".to_owned(), "<styleSheet/>".to_owned()),
            (
                "xl/comments1.xml".to_owned(),
                format!("<comments {NS}><commentList><comment ref=\"A1\"><text><t>메모 내용</t></text></comment></commentList></comments>"),
            ),
            (
                "xl/externalLinks/externalLink1.xml".to_owned(),
                format!("<externalLink {NS}><externalBook><sheetDataSet><sheetData><row r=\"1\"><cell r=\"A1\"><v>외부 값</v></cell></row></sheetData></sheetDataSet></externalBook></externalLink>"),
            ),
            (
                "docProps/core.xml".to_owned(),
                "<cp:coreProperties><dc:creator>author name</dc:creator></cp:coreProperties>".to_owned(),
            ),
        ];
        parts.extend(
            extra
                .iter()
                .map(|(name, _, xml)| (name.to_string(), xml.clone())),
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

    /// A workbook of one visible worksheet `xl/worksheets/sheet1.xml`.
    fn single(sheet: String, shared: Option<String>) -> Vec<u8> {
        let mut extra = vec![("xl/worksheets/sheet1.xml", WORKSHEET_CONTENT_TYPE, sheet)];
        let mut rels = rel("rId1", "worksheet", "worksheets/sheet1.xml");
        if let Some(shared) = shared {
            extra.push(("xl/sharedStrings.xml", SHARED_STRINGS_CONTENT_TYPE, shared));
            rels.push_str(&rel("rId2", "sharedStrings", "sharedStrings.xml"));
        }
        build(&parts(
            &[("값", r#"sheetId="1" r:id="rId1""#)],
            &rels,
            &extra,
        ))
    }

    #[test]
    fn xlsx_sheets_follow_the_workbook_list_not_ids_or_entry_names() {
        let bytes = build(&parts(
            &[
                ("나중", r#"sheetId="7" r:id="rId2""#),
                ("처음 &amp; 끝", r#"sheetId="1" r:id="rId1""#),
            ],
            &[
                rel("rId1", "worksheet", "worksheets/sheet1.xml"),
                rel("rId2", "worksheet", "/xl/worksheets/sheet2.xml"),
                // In the package but not in the list.
                rel("rId9", "worksheet", "worksheets/sheet3.xml"),
            ]
            .concat(),
            &[
                (
                    "xl/worksheets/sheet1.xml",
                    WORKSHEET_CONTENT_TYPE,
                    one("첫 파일"),
                ),
                (
                    "xl/worksheets/sheet2.xml",
                    WORKSHEET_CONTENT_TYPE,
                    one("둘째 파일"),
                ),
                (
                    "xl/worksheets/sheet3.xml",
                    WORKSHEET_CONTENT_TYPE,
                    one("목록 밖"),
                ),
            ],
        ));
        let text = extract_text(&bytes).unwrap();
        assert_eq!(
            text,
            "[시트 1: 나중]\nA1: 둘째 파일\n\n[시트 2: 처음 & 끝]\nA1: 첫 파일"
        );
        for absent in [
            "목록 밖",
            "메모",
            "외부 값",
            "author",
            "example.com",
            "머리글",
            "비밀",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn xlsx_korean_shared_strings_sparse_cells_types_and_formula_caches() {
        let shared = format!(
            concat!(
                r#"<sst {} count="3" uniqueCount="3"><si><t>이름</t></si>"#,
                r#"<si><r><rPr><b/></rPr><t>서울</t></r><r><t xml:space="preserve"> 특별시</t></r><rPh sb="0" eb="2"><t>ソウル</t></rPh><phoneticPr fontId="1"/></si>"#,
                "<si><t>줄_x000A_바꿈\t_x005F_x0041_</t></si></sst>"
            ),
            NS
        );
        let rows = concat!(
            r#"<row r="1" spans="1:3"><c r="A1" t="s"><v>0</v></c><c r="C1" s="2" t="s"><v>1</v></c></row>"#,
            r#"<row r="3"><c r="B3"><v>3.5</v></c><c t="b"><v>1</v></c><c t="e"><v>#DIV/0!</v></c></row>"#,
            r#"<row r="4"><c r="A4" t="d"><v>2026-11-21T00:00:00</v></c><c r="B4" t="str"><f>CONCAT("가","나")</f><v>가나</v></c>"#,
            r#"<c r="C4"><f>SUM(B3:B3)</f><v>3.5</v></c><c r="D4"><f>NOW()</f></c><c r="E4" s="1"/><c r="F4" t="str"><f>"&lt;b&gt;"</f><v>&lt;b&gt;</v></c></row>"#,
            r#"<row><c r="AA5" t="inlineStr"><is><r><t>인라인</t></r><rPh><t>いん</t></rPh></is></c><c r="XFD5" t="s"><v>2</v></c></row>"#,
            r#"<row r="1048576"><c r="A1048576" s="3"><v>45000</v></c></row>"#,
        );
        let text = extract_text(&single(worksheet("", rows), Some(shared))).unwrap();
        assert_eq!(
            text,
            "[시트 1: 값]\nA1: 이름\tC1: 서울 특별시\nB3: 3.5\tC3: TRUE\tD3: #DIV/0!\n\
             A4: 2026-11-21T00:00:00\tB4: 가나\tC4: 3.5\tF4: <b>\n\
             AA5: 인라인\tXFD5: 줄 바꿈 _x0041_\nA1048576: 45000"
        );
        for absent in ["CONCAT", "SUM", "NOW", "ソウル", "いん", "D4", "E4"] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn xlsx_hidden_sheets_rows_and_columns_and_chart_sheets_are_left_out() {
        let visible = worksheet(
            r#"<cols><col min="2" max="3" width="0" hidden="1"/><col min="5" max="5" width="9" hidden="0"/><col min="3" max="3" hidden="true"/></cols>"#,
            &format!(
                r#"<row r="1">{}{}{}{}{}</row><row r="2" hidden="1">{}</row><row r="3">{}</row>"#,
                inline("A1", "보임"),
                inline("B1", "숨은 열"),
                inline("C1", "숨은 열"),
                inline("D1", "다음 열"),
                inline("E1", "보이는 열"),
                inline("A2", "숨은 행"),
                inline("A3", "셋째 행"),
            ),
        );
        let sheets = [
            ("보임", r#"sheetId="1" r:id="rId1""#),
            ("숨김", r#"sheetId="2" state="hidden" r:id="rId2""#),
            ("아주 숨김", r#"sheetId="3" state="veryHidden" r:id="rId3""#),
            ("차트", r#"sheetId="4" r:id="rId4""#),
            ("넷째", r#"sheetId="5" r:id="rId5""#),
        ];
        let rels = [
            rel("rId1", "worksheet", "worksheets/sheet1.xml"),
            rel("rId2", "worksheet", "worksheets/sheet2.xml"),
            rel("rId3", "worksheet", "worksheets/sheet3.xml"),
            rel("rId4", "chartsheet", "chartsheets/sheet1.xml"),
            rel("rId5", "worksheet", "./worksheets/../worksheets/sheet5.xml"),
        ]
        .concat();
        let extra = [
            ("xl/worksheets/sheet1.xml", WORKSHEET_CONTENT_TYPE, visible),
            (
                "xl/worksheets/sheet2.xml",
                WORKSHEET_CONTENT_TYPE,
                one("숨긴 시트"),
            ),
            (
                "xl/worksheets/sheet3.xml",
                WORKSHEET_CONTENT_TYPE,
                one("아주 숨긴 시트"),
            ),
            (
                "xl/worksheets/sheet5.xml",
                WORKSHEET_CONTENT_TYPE,
                one("끝"),
            ),
        ];
        assert_eq!(
            extract_text(&build(&parts(&sheets, &rels, &extra))).unwrap(),
            "[시트 1: 보임]\nA1: 보임\tD1: 다음 열\tE1: 보이는 열\nA3: 셋째 행\n\n[시트 5: 넷째]\nA1: 끝"
        );
        // Only hidden sheets, or only cells without a value, is no text.
        assert_eq!(
            extract_text(&build(&parts(&sheets[1..3], &rels, &extra))).unwrap_err(),
            XLSX_EMPTY
        );
        let blank = worksheet(
            "",
            r#"<row r="1"><c r="A1"><f>A2</f></c><c r="B1" s="1"/><c r="C1" t="inlineStr"><is><t> </t></is></c></row>"#,
        );
        assert_eq!(extract_text(&single(blank, None)).unwrap_err(), XLSX_EMPTY);
    }

    #[test]
    fn xlsx_missing_external_duplicate_or_foreign_sheets_are_refused() {
        let good = rel("rId1", "worksheet", "worksheets/sheet1.xml");
        let extra = [(
            "xl/worksheets/sheet1.xml",
            WORKSHEET_CONTENT_TYPE,
            one("글"),
        )];
        let listed = |sheets: &[(&str, &str)], rels: &str| build(&parts(sheets, rels, &extra));
        let first = ("시트", r#"sheetId="1" r:id="rId1""#);
        assert!(extract_text(&listed(&[first], &good)).is_ok());
        assert!(extract_text(&listed(
            &[first],
            &rel("rId1", "worksheet", "../xl/worksheets/sheet1.xml")
        ))
        .is_ok());

        let mut cases = vec![
            // An id with no relationship, none at all, an empty list.
            listed(&[("시트", r#"sheetId="1" r:id="rId9""#)], &good),
            listed(&[("시트", r#"sheetId="1""#)], &good),
            listed(&[], &good),
            // The same part twice, the same name twice (letter case aside).
            listed(&[first, ("둘째", r#"sheetId="2" r:id="rId1""#)], &good),
            listed(
                &[
                    ("Data", r#"sheetId="1" r:id="rId1""#),
                    ("data", r#"sheetId="2" r:id="rId2""#),
                ],
                &format!(
                    "{good}{}",
                    rel("rId2", "worksheet", "worksheets/sheet2.xml")
                ),
            ),
            // An id given twice, an external worksheet, a relationship of
            // another kind, a part of another content type, a part that is
            // not in the package.
            listed(&[first], &format!("{good}{good}")),
            listed(&[first], &good.replace("/>", r#" TargetMode="External"/>"#)),
            listed(&[first], &rel("rId1", "styles", "worksheets/sheet1.xml")),
            listed(&[first], &rel("rId1", "worksheet", "comments1.xml")),
            listed(&[first], &rel("rId1", "worksheet", "worksheets/sheet2.xml")),
        ];
        for target in [
            "../../worksheets/sheet1.xml",
            "https://example.com/sheet1.xml",
            "file:///C:/sheet1.xml",
            "worksheets\\sheet1.xml",
            "worksheets/%73heet1.xml",
            "worksheets//sheet1.xml",
            "",
        ] {
            cases.push(listed(&[first], &rel("rId1", "worksheet", target)));
        }
        let mut no_rels = parts(&[first], &good, &extra);
        no_rels.retain(|(name, _)| name != WORKBOOK_RELS);
        cases.push(build(&no_rels));
        for (i, bytes) in cases.iter().enumerate() {
            assert_eq!(
                extract_text(bytes).unwrap_err(),
                XLSX_SHEETS_INVALID,
                "case {i}"
            );
        }
    }

    #[test]
    fn xlsx_bad_cells_rows_and_strings_are_refused() {
        let row = |cells: &str| worksheet("", &format!(r#"<row r="1">{cells}</row>"#));
        let shared = Some(format!("<sst {NS}><si><t>하나</t></si></sst>"));
        assert!(extract_text(&single(
            row(r#"<c r="A1" t="s"><v>0</v></c>"#),
            shared.clone()
        ))
        .is_ok());
        for (sheet, shared) in [
            // A shared string out of the table, or with no table.
            (row(r#"<c r="A1" t="s"><v>1</v></c>"#), shared.clone()),
            (row(r#"<c r="A1" t="s"><v>0</v></c>"#), None),
            (row(r#"<c r="A1" t="s"><v>-1</v></c>"#), shared.clone()),
            // Unknown types and values.
            (row(r#"<c r="A1" t="x"><v>1</v></c>"#), None),
            (row(r#"<c r="A1"><v>열</v></c>"#), None),
            (row(r#"<c r="A1"><v>NaN</v></c>"#), None),
            (row(r#"<c r="A1" t="b"><v>2</v></c>"#), None),
            // Cells of another row, backwards, twice or out of the sheet.
            (row(r#"<c r="A2"><v>1</v></c>"#), None),
            (row(r#"<c r="B1"><v>1</v></c><c r="A1"><v>1</v></c>"#), None),
            (row(r#"<c r="A1"><v>1</v></c><c r="A1"><v>2</v></c>"#), None),
            (row(r#"<c r="XFE1"><v>1</v></c>"#), None),
            (row(r#"<c r="a1"><v>1</v></c>"#), None),
            (row(r#"<c r="A01"><v>1</v></c>"#), None),
            (row(r#"<c r="A1"><v>1</v><v>2</v></c>"#), None),
            // Rows backwards, out of the sheet, flags that are not boolean.
            (worksheet("", r#"<row r="2"/><row r="1"/>"#), None),
            (worksheet("", r#"<row r="1048577"/>"#), None),
            (worksheet("", r#"<row r="1" hidden="yes"/>"#), None),
            (
                worksheet(r#"<cols><col min="3" max="2" hidden="1"/></cols>"#, ""),
                None,
            ),
            // Columns after the data, a DTD, an unknown entity, bad XML.
            (
                worksheet("", "").replace(
                    "<headerFooter>",
                    r#"<cols><col min="1" max="1" hidden="1"/></cols><headerFooter>"#,
                ),
                None,
            ),
            (format!("<!DOCTYPE worksheet []>{}", one("글")), None),
            (one("&nbsp;"), None),
            (one("<b>"), None),
        ] {
            assert_eq!(
                extract_text(&single(sheet.clone(), shared)).unwrap_err(),
                XLSX_DAMAGED,
                "{sheet}"
            );
        }
        // An external shared string table.
        let external = parts(
            &[("값", r#"sheetId="1" r:id="rId1""#)],
            &format!(
                "{}{}",
                rel("rId1", "worksheet", "worksheets/sheet1.xml"),
                rel("rId2", "sharedStrings", "https://example.com/sst.xml")
                    .replace("/>", r#" TargetMode="External"/>"#)
            ),
            &[(
                "xl/worksheets/sheet1.xml",
                WORKSHEET_CONTENT_TYPE,
                one("글"),
            )],
        );
        assert_eq!(extract_text(&build(&external)).unwrap_err(), XLSX_DAMAGED);
    }

    #[test]
    fn xlsx_package_must_be_a_standard_workbook_strict_or_transitional() {
        let good = single(one("글"), None);
        assert_eq!(extract_text(&good).unwrap(), "[시트 1: 값]\nA1: 글");
        for kind in ["sheet.macroEnabled.main+xml", "template.main+xml"] {
            let mut p = parts(
                &[("값", r#"sheetId="1" r:id="rId1""#)],
                &rel("rId1", "worksheet", "worksheets/sheet1.xml"),
                &[(
                    "xl/worksheets/sheet1.xml",
                    WORKSHEET_CONTENT_TYPE,
                    one("글"),
                )],
            );
            p[0].1 = p[0].1.replace("sheet.main+xml", kind);
            assert_eq!(
                extract_text(&build(&p)).unwrap_err(),
                XLSX_DAMAGED,
                "{kind}"
            );
        }
        // Strict namespaces under other prefixes; a worksheet typed by the
        // default of its extension.
        let types = format!(
            r#"<t:Types xmlns:t="http://schemas.openxmlformats.org/package/2006/content-types"><t:Override PartName="/XL/Workbook.xml" ContentType="{MAIN_CONTENT_TYPE}"/><t:Default Extension="xml" ContentType="{WORKSHEET_CONTENT_TYPE}"/></t:Types>"#
        );
        let workbook = r#"<x:workbook xmlns:x="http://purl.oclc.org/ooxml/spreadsheetml/main" xmlns:k="http://purl.oclc.org/ooxml/officeDocument/relationships"><x:sheets><x:sheet name="엄격" sheetId="1" k:id="s1"/></x:sheets></x:workbook>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="s1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/worksheet" Target="/xl/worksheets/a.xml"/></Relationships>"#;
        let sheet = r#"<x:worksheet xmlns:x="http://purl.oclc.org/ooxml/spreadsheetml/main"><x:sheetData><x:row><x:c><x:v>1.5E-3</x:v></x:c></x:row></x:sheetData></x:worksheet>"#;
        let bytes = package(
            &[
                ("[Content_Types].xml", types.as_bytes()),
                ("xl/workbook.xml", workbook.as_bytes()),
                ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
                ("xl/worksheets/a.xml", sheet.as_bytes()),
            ],
            CompressionMethod::Stored,
        );
        assert_eq!(extract_text(&bytes).unwrap(), "[시트 1: 엄격]\nA1: 1.5E-3");
        // A Word document, not a package, or too large.
        let docx = crate::docx_text::samples::docx("<w:p/>", CompressionMethod::Deflated);
        assert_eq!(extract_text(&docx).unwrap_err(), XLSX_DAMAGED);
        assert_eq!(
            extract_text(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1").unwrap_err(),
            XLSX_DAMAGED
        );
        let mut big = good;
        big.resize(MAX_XLSX_BYTES + 1, 0);
        assert_eq!(extract_text(&big).unwrap_err(), XLSX_TOO_LARGE);
    }

    #[test]
    fn xlsx_sheet_count_and_text_are_bounded() {
        let sheets: Vec<(String, String)> = (0..=MAX_SHEETS)
            .map(|i| (format!("s{i}"), format!(r#"sheetId="{i}" r:id="rId{i}""#)))
            .collect();
        let sheets: Vec<(&str, &str)> = sheets
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(
            extract_text(&build(&parts(&sheets, "", &[]))).unwrap_err(),
            XLSX_TOO_MANY_SHEETS
        );
        let long = one(&"가".repeat(MAX_TEXT_CHARS));
        assert_eq!(
            extract_text(&single(long, None)).unwrap_err(),
            XLSX_TEXT_TOO_LONG
        );
    }

    /// A workbook of one sheet of `rows`, with the given `workbookPr` and
    /// the whole text of an internal styles part typed as styles.
    fn dated(workbook_pr: &str, styles: &str, rows: &str) -> Vec<u8> {
        let mut p = parts(
            &[("값", r#"sheetId="1" r:id="rId1""#)],
            &rel("rId1", "worksheet", "worksheets/sheet1.xml"),
            &[(
                "xl/worksheets/sheet1.xml",
                WORKSHEET_CONTENT_TYPE,
                worksheet("", rows),
            )],
        );
        p[0].1 = p[0].1.replace(
            "</Types>",
            &format!(
                r#"<Override PartName="/xl/styles.xml" ContentType="{STYLES_CONTENT_TYPE}"/></Types>"#
            ),
        );
        p[1].1 = p[1].1.replace("<workbookPr/>", workbook_pr);
        for (name, xml) in p.iter_mut() {
            if name == "xl/styles.xml" {
                *xml = styles.to_owned();
            }
        }
        build(&p)
    }

    fn date_styles() -> String {
        format!(
            concat!(
                r#"<styleSheet {}><numFmts count="3">"#,
                r#"<numFmt numFmtId="164" formatCode="yyyy\-mm\-dd\ hh:mm:ss"/>"#,
                r#"<numFmt numFmtId="165" formatCode="yyyy&quot;년&quot;"/>"#,
                r#"<numFmt numFmtId="166" formatCode="YYYY-MM-DD"/></numFmts>"#,
                r#"<cellStyleXfs count="1"><xf numFmtId="14"/></cellStyleXfs>"#,
                r#"<cellXfs count="9"><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="164"/>"#,
                r#"<xf numFmtId="165"/><xf numFmtId="21"/><xf numFmtId="46"/>"#,
                r#"<xf numFmtId="166"><alignment/></xf><xf numFmtId="22"/><xf numFmtId="14" applyNumberFormat="0"/></cellXfs></styleSheet>"#
            ),
            NS
        )
    }

    #[test]
    fn xlsx_formatted_dates_show_as_dates_and_plain_numbers_stay() {
        let rows = concat!(
            r#"<row r="1"><c r="A1"><v>40729</v></c><c r="B1" s="1"><v>40729</v></c>"#,
            r#"<c r="C1" s="2"><v>40729.75</v></c><c r="D1" s="3"><v>40729</v></c>"#,
            r#"<c r="E1" s="4"><v>0.5</v></c><c r="F1" s="5"><v>0.5</v></c>"#,
            r#"<c r="G1" s="1"><f>A1</f><v>40729</v></c><c r="H1" s="6"><v>40729</v></c></row>"#,
            r#"<row r="2"><c r="A2" s="1"><v>60</v></c><c r="B2" s="1"><v>61</v></c>"#,
            r#"<c r="C2" s="1"><v>59</v></c><c r="D2" s="1"><v>0</v></c>"#,
            r#"<c r="E2" s="1"><v>2958466</v></c><c r="F2" s="2"><v>40729.999999</v></c>"#,
            r#"<c r="G2" s="1" t="str"><v>40729</v></c><c r="H2" s="99"><v>40729</v></c>"#,
            r#"<c r="I2" s="7"><v>40729.5</v></c><c r="J2" s="1"><f>NOW()</f><v></v></c><c r="K2" s="8"><v>40729</v></c></row>"#,
        );
        let text = extract_text(&dated("<workbookPr/>", &date_styles(), rows)).unwrap();
        assert_eq!(
            text,
            "[시트 1: 값]\nA1: 40729\tB1: 2011-07-05\tC1: 2011-07-05 18:00:00\tD1: 40729\t\
             E1: 12:00:00\tF1: 0.5\tG1: 2011-07-05\tH1: 2011-07-05\n\
             A2: 60\tB2: 1900-03-01\tC2: 1900-02-28\tD2: 0\tE2: 2958466\t\
             F2: 2011-07-06 00:00:00\tG2: 40729\tH2: 40729\tI2: 2011-07-05 12:00:00\tK2: 40729"
        );
    }

    #[test]
    fn xlsx_1904_workbooks_count_from_1904_and_bad_styles_keep_numbers() {
        let rows = r#"<row r="1"><c r="A1" s="1"><v>39267</v></c><c r="B1" s="1"><v>0</v></c><c r="C1" s="1"><v>60</v></c></row>"#;
        let text = extract_text(&dated(
            r#"<workbookPr date1904="1"/>"#,
            &date_styles(),
            rows,
        ))
        .unwrap();
        assert_eq!(
            text,
            "[시트 1: 값]\nA1: 2011-07-05\tB1: 1904-01-01\tC1: 1904-03-01"
        );
        // No styles, unclear or damaged ones: the numbers as written.
        let plain = "[시트 1: 값]\nA1: 39267\tB1: 0\tC1: 60";
        for styles in [
            "<styleSheet/>",
            "<styleSheet",
            r#"<styleSheet><cellXfs><xf numFmtId="x"/></cellXfs></styleSheet>"#,
        ] {
            let styles = if styles.contains("cellXfs") {
                styles.replace("<styleSheet>", &format!("<styleSheet {NS}>"))
            } else {
                styles.to_owned()
            };
            assert_eq!(
                extract_text(&dated("<workbookPr/>", &styles, rows)).unwrap(),
                plain,
                "{styles}"
            );
        }
    }

    #[test]
    fn xlsx_date_serials_convert_by_calendar_fields() {
        use super::dates::Kind;
        let formats = |serial: f64, kind| dates_format(serial, kind);
        assert_eq!(
            formats(40729.0, Kind::Date).as_deref(),
            Some("2011-07-05")
        );
        assert_eq!(formats(60.0, Kind::Date), None);
        assert_eq!(formats(40729.999999, Kind::Date).as_deref(), Some("2011-07-05"));
        assert_eq!(formats(60.5, Kind::Time).as_deref(), Some("12:00:00"));
        assert_eq!(
            formats(2_958_465.0, Kind::Date).as_deref(),
            Some("9999-12-31")
        );
        assert_eq!(formats(-1.0, Kind::Date), None);
        assert_eq!(formats(1.0, Kind::Date).as_deref(), Some("1900-01-01"));
    }

    fn dates_format(serial: f64, kind: super::dates::Kind) -> Option<String> {
        super::dates::format(serial, false, kind)
    }

    #[test]
    fn xlsx_names_columns_and_previews() {
        assert!(is_xlsx_name("매출.xlsx"));
        assert!(is_xlsx_name("A.XLSX"));
        for name in ["a.xls", "a.xlsm", "a.xltx", "a.xlsb", ".xlsx", "a.xlsx.txt"] {
            assert!(!is_xlsx_name(name), "{name}");
        }
        for (column, name) in [
            (1, "A"),
            (26, "Z"),
            (27, "AA"),
            (702, "ZZ"),
            (703, "AAA"),
            (16_384, "XFD"),
        ] {
            assert_eq!(column_name(column), name);
            assert_eq!(cell_ref(&format!("{name}7")), Some((column, 7)));
        }
        assert!(hidden_column(&merge(vec![(5, 9), (1, 2), (3, 3)]), 3));
        assert!(!hidden_column(&merge(vec![(5, 9), (1, 2)]), 4));
        assert_eq!(
            preview("[시트 1: 값]\nA1: 첫\tB1: 둘"),
            "[시트 1: 값] A1: 첫 B1: 둘"
        );
    }
}
