//! What the text readers of Office packages (`.docx`, `.pptx`, `.xlsx`) share: a
//! bounded ZIP package, its parts read by exact name and as UTF-8, the
//! manifest of content types, a strict XML reader and the tidying of the
//! text that is kept.
//!
//! Every input is bounded: the number of entries and the length of their
//! names, the bytes actually decompressed of each part and of all the parts
//! read together, and the depth of the XML. This module performs no file I/O.

use crate::page_context::clean_text;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

/// Most entries a package may list.
pub const MAX_ENTRIES: usize = 4_096;
/// Most bytes of one entry name.
pub const MAX_ENTRY_NAME_BYTES: usize = 1_024;
/// Most bytes `[Content_Types].xml` may decompress to.
pub const MAX_CONTENT_TYPES_BYTES: u64 = 1024 * 1024;
/// Most elements open at once.
pub const MAX_XML_DEPTH: usize = 256;

const CONTENT_TYPES: &str = "[Content_Types].xml";
const NS_CONTENT_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";

/// Why a package is refused; each reader turns it into its own sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageError {
    /// Not a ZIP package, or a part that is missing, malformed or unsafe.
    Damaged,
    /// A part, or all the parts read together, past their bound.
    TooLarge,
}

/// An opened package and how many decompressed bytes may still be read.
pub struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    remaining: u64,
}

impl<'a> Package<'a> {
    /// The package of `bytes`, of which at most `total` decompressed bytes
    /// will be read, all parts together. The size of `bytes` itself is the
    /// caller's to check.
    pub fn open(bytes: &'a [u8], total: u64) -> Result<Self, PackageError> {
        // A ZIP package begins with a local file header.
        if !bytes.starts_with(b"PK\x03\x04") {
            return Err(PackageError::Damaged);
        }
        let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| PackageError::Damaged)?;
        if archive.is_empty() || archive.len() > MAX_ENTRIES || archive.has_duplicate_names() {
            return Err(PackageError::Damaged);
        }
        if archive
            .file_names_raw()
            .any(|name| name.is_empty() || name.len() > MAX_ENTRY_NAME_BYTES)
        {
            return Err(PackageError::Damaged);
        }
        Ok(Self {
            archive,
            remaining: total,
        })
    }

    /// Whether an entry of exactly this name is listed.
    pub fn has(&self, name: &str) -> bool {
        self.archive.index_for_name_raw(name.as_bytes()).is_some()
    }

    /// One part by its exact entry name, decompressed up to `max` bytes and
    /// what is left of the total, as UTF-8.
    pub fn read(&mut self, name: &str, max: u64) -> Result<String, PackageError> {
        let text = read_part(&mut self.archive, name, max.min(self.remaining))?;
        self.remaining -= text.len() as u64;
        Ok(text)
    }

    /// The manifest of content types, which every package has.
    pub fn content_types(&mut self) -> Result<ContentTypes, PackageError> {
        let xml = self.read(CONTENT_TYPES, MAX_CONTENT_TYPES_BYTES)?;
        ContentTypes::parse(&xml)
    }
}

/// One part by its exact entry name, decompressed up to `max` bytes, as
/// UTF-8 (a byte order mark is dropped).
pub fn read_part(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
    max: u64,
) -> Result<String, PackageError> {
    let index = archive
        .index_for_name_raw(name.as_bytes())
        .ok_or(PackageError::Damaged)?;
    let entry = archive.by_index(index).map_err(|_| PackageError::Damaged)?;
    if !entry.is_file()
        || entry.encrypted()
        || !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        )
    {
        return Err(PackageError::Damaged);
    }
    // What the entry says of itself, then what it really gives.
    if entry.size() > max {
        return Err(PackageError::TooLarge);
    }
    let mut data = Vec::with_capacity(entry.size().min(1024 * 1024) as usize);
    entry
        .take(max + 1)
        .read_to_end(&mut data)
        .map_err(|_| PackageError::Damaged)?;
    if data.len() as u64 > max {
        return Err(PackageError::TooLarge);
    }
    let data = match data.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => rest.to_vec(),
        None => data,
    };
    String::from_utf8(data).map_err(|_| PackageError::Damaged)
}

/// `[Content_Types].xml`: the `Override` of each part and the `Default` of
/// each extension, as written.
pub struct ContentTypes {
    overrides: Vec<(String, String)>,
    defaults: Vec<(String, String)>,
}

impl ContentTypes {
    /// A `Types` root of the package namespace, read to its end.
    fn parse(xml: &str) -> Result<Self, PackageError> {
        let mut reader = reader(xml);
        let mut depth = 0usize;
        let mut root = false;
        let mut types = Self {
            overrides: Vec::new(),
            defaults: Vec::new(),
        };
        loop {
            let (resolved, event) = reader
                .read_resolved_event()
                .map_err(|_| PackageError::Damaged)?;
            let ours = namespace(&resolved)? == Some(NS_CONTENT_TYPES);
            let (element, level) = match event {
                Event::DocType(_) => return Err(PackageError::Damaged),
                Event::Start(element) => {
                    depth += 1;
                    if depth > MAX_XML_DEPTH {
                        return Err(PackageError::Damaged);
                    }
                    (element, depth)
                }
                Event::Empty(element) => (element, depth + 1),
                Event::End(_) => {
                    depth = depth.saturating_sub(1);
                    continue;
                }
                Event::Eof => break,
                _ => continue,
            };
            let local = element.local_name();
            let local: &str = local.as_ref();
            if level == 1 {
                if root || !ours || local != "Types" {
                    return Err(PackageError::Damaged);
                }
                root = true;
            } else if level == 2 && ours {
                let (list, key) = match local {
                    "Override" => (&mut types.overrides, "PartName"),
                    "Default" => (&mut types.defaults, "Extension"),
                    _ => continue,
                };
                let key = attribute(&element, key)?.ok_or(PackageError::Damaged)?;
                let kind = attribute(&element, "ContentType")?.ok_or(PackageError::Damaged)?;
                if key.is_empty() || kind.trim().is_empty() {
                    return Err(PackageError::Damaged);
                }
                list.push((key, kind.trim().to_owned()));
            }
        }
        if !root || depth != 0 {
            return Err(PackageError::Damaged);
        }
        Ok(types)
    }

    /// The content type an `Override` gives a part (`/word/document.xml`),
    /// compared without regard to case; a part named twice is refused.
    pub fn override_of(&self, part: &str) -> Result<Option<&str>, PackageError> {
        let mut found = None;
        for (name, kind) in &self.overrides {
            if name.eq_ignore_ascii_case(part) {
                if found.is_some() {
                    return Err(PackageError::Damaged);
                }
                found = Some(kind.as_str());
            }
        }
        Ok(found)
    }

    /// The content type of a part: its `Override`, or else the `Default` of
    /// its extension.
    pub fn type_of(&self, part: &str) -> Result<Option<&str>, PackageError> {
        if let Some(kind) = self.override_of(part)? {
            return Ok(Some(kind));
        }
        let Some((_, extension)) = part.rsplit_once('.') else {
            return Ok(None);
        };
        Ok(self
            .defaults
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(extension))
            .map(|(_, kind)| kind.as_str()))
    }
}

/// A strict reader: end names must match, no dangling `&`.
pub fn reader(xml: &str) -> NsReader<&[u8]> {
    let mut reader = NsReader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = true;
    config.allow_unmatched_ends = false;
    config.allow_dangling_amp = false;
    config.expand_empty_elements = false;
    config.trim_text(false);
    reader
}

/// The namespace an element or attribute is bound to, if any. A prefix that
/// is not declared is not well-formed XML.
pub fn namespace<'r>(resolved: &ResolveResult<'r>) -> Result<Option<&'r str>, PackageError> {
    match resolved {
        ResolveResult::Bound(Namespace(uri)) => Ok(Some(*uri)),
        ResolveResult::Unbound => Ok(None),
        ResolveResult::Unknown(_) => Err(PackageError::Damaged),
    }
}

/// The value after XML 1.0 whitespace and entity normalization.
pub fn attribute_value(
    attr: &quick_xml::events::attributes::Attribute<'_>,
) -> Result<String, PackageError> {
    attr.normalized_value(quick_xml::XmlVersion::Explicit1_0)
        .map(|value| value.into_owned())
        .map_err(|_| PackageError::Damaged)
}

/// An attribute by its qualified name.
pub fn attribute(element: &BytesStart<'_>, name: &str) -> Result<Option<String>, PackageError> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|_| PackageError::Damaged)?;
        if attribute.key.as_ref() == name {
            return attribute_value(&attribute).map(Some);
        }
    }
    Ok(None)
}

/// The character of a reference: a character reference, or one of the five
/// entities of XML. Every other entity is refused.
pub fn reference_char(reference: &BytesRef<'_>) -> Result<char, PackageError> {
    if reference.is_char_ref() {
        return reference
            .resolve_char_ref()
            .map_err(|_| PackageError::Damaged)?
            .ok_or(PackageError::Damaged);
    }
    let name: &str = reference;
    Ok(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "apos" => '\'',
        "quot" => '"',
        _ => return Err(PackageError::Damaged),
    })
}

/// `\n` line ends, no control or direction override characters but line
/// feeds and tabs, no blanks at line ends, at most one empty line in a row,
/// no blank edges.
pub fn tidy(raw: &str) -> String {
    let cleaned = clean_text(raw);
    let mut out = String::with_capacity(cleaned.len());
    let mut blank = 0usize;
    for line in cleaned.split('\n') {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

/// The first characters of a text on one line, as a chip shows them.
pub fn preview(text: &str, chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for word in text.split_whitespace() {
        if count == chars {
            break;
        }
        if count > 0 {
            out.push(' ');
            count += 1;
        }
        for c in word.chars() {
            if count >= chars {
                return out;
            }
            out.push(c);
            count += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docx_text::samples::package;

    #[test]
    fn office_package_bounds_each_part_and_all_parts_together() {
        let bytes = package(
            &[("a.xml", &b"123456"[..]), ("b.xml", &b"123456"[..])],
            CompressionMethod::Deflated,
        );
        // Each part within its own bound, both past the total.
        let mut package = Package::open(&bytes, 10).unwrap();
        assert_eq!(package.read("a.xml", 6).unwrap(), "123456");
        assert_eq!(
            package.read("b.xml", 6).unwrap_err(),
            PackageError::TooLarge
        );
        // One part past its own bound; a missing part.
        let mut package = Package::open(&bytes, 100).unwrap();
        assert_eq!(
            package.read("a.xml", 5).unwrap_err(),
            PackageError::TooLarge
        );
        assert_eq!(package.read("c.xml", 5).unwrap_err(), PackageError::Damaged);
        assert!(package.has("b.xml") && !package.has("B.xml"));
    }
}
