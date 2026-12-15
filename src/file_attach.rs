//! Files the user uploads to attach them to the next message
//! (docs/CEF_C11_FILES.md): what kind of file the bytes are, the text of a
//! text file and the size of an image. This module performs no I/O; the
//! host hands over the bytes of `POST /v1/attach-file` and the shell core
//! puts the result into the attachment list.
//!
//! The kind is decided by the name's extension, the MIME type the browser
//! gave and the first bytes. Where they disagree the bytes win: an image
//! under a text name is an image, and something that claims to be an image
//! without being one is refused.
//!
//! A conversation of the new agent runtime takes a file in another way
//! (docs/CEF_R5_CONTEXT.md, 2): the file is kept as it is and the model
//! reads it with `read_file`, so nothing of its text is cut here and its
//! limits are other ones ([`classify_staged`]).

use crate::page_context::{clean_text, excluded_control, MAX_TEXT_CHARS};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, sync::Arc};

/// Most bytes one upload may have; the host stops reading beyond it.
pub const MAX_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TEXT_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Most images one message carries.
pub const MAX_IMAGES: usize = 3;
/// A file name as it is kept and shown.
pub const MAX_NAME_CHARS: usize = 200;
/// The percent-encoded name header.
const MAX_NAME_HEADER_BYTES: usize = 4_096;

pub const UPLOAD_TOO_LARGE: &str = "파일은 8MB까지 올릴 수 있습니다.";
pub const IMAGE_UNSUPPORTED: &str = "이 공급자는 이미지를 받을 수 없습니다.";
pub const TOO_MANY_IMAGES: &str = "이미지는 3장까지 첨부할 수 있습니다.";
/// Most bytes of a file a conversation of the new agent runtime takes; the
/// host stops reading an upload beyond it.
pub const MAX_STAGED_BYTES: usize = 32 * 1024 * 1024;
pub const STAGED_TOO_LARGE: &str = "파일은 32MB까지 첨부할 수 있습니다.";
/// What a file of no kind that is taken is refused with
/// (docs/CEF_R5_CONTEXT.md, 2.1).
pub const STAGED_UNSUPPORTED: &str = "이미지, PDF, Word(.docx), PowerPoint(.pptx), Excel(.xlsx), 한글(.hwpx), 글·코드 파일을 첨부할 수 있습니다.";
pub const NOT_A_PDF: &str = "PDF 파일의 내용이 PDF 형식이 아닙니다.";
pub const OFFICE_NOT_YET: &str = "Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.";
pub const VIDEO_NOT_YET: &str = "동영상은 아직 첨부할 수 없습니다.";
const BAD_NAME: &str = "파일 이름이 올바르지 않습니다.";
const EMPTY: &str = "빈 파일은 첨부할 수 없습니다.";
pub(crate) const UNSUPPORTED: &str =
    "지원하지 않는 파일 형식입니다. 글 파일과 PNG·JPEG·WebP·GIF 이미지만 첨부할 수 있습니다.";
const TEXT_TOO_LARGE: &str = "글 파일은 1MB까지 첨부할 수 있습니다.";
const NOT_TEXT: &str = "UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.";
const IMAGE_TOO_LARGE: &str = "이미지는 5MB까지 첨부할 수 있습니다.";
const NOT_AN_IMAGE: &str = "이미지 파일의 내용이 이미지 형식이 아닙니다.";
const IMAGE_DAMAGED: &str = "이미지가 손상되어 크기를 읽을 수 없습니다.";

/// The extensions of the text files that can be attached.
const TEXT_EXTENSIONS: [&str; 23] = [
    "txt", "md", "csv", "tsv", "json", "xml", "yaml", "yml", "log", "html", "css", "js", "ts",
    "py", "rs", "java", "c", "cpp", "h", "go", "sh", "ps1", "sql",
];
const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];
/// The text and code files a conversation of the new agent runtime takes:
/// the list of Naru runtime specification 3.2 and what the old
/// structure took beside it.
const STAGED_TEXT_EXTENSIONS: [&str; 31] = [
    "css", "csv", "env", "htm", "html", "js", "json", "jsonl", "jsx", "log", "markdown", "md",
    "mjs", "py", "sh", "sql", "toml", "ts", "tsx", "tsv", "txt", "xml", "yaml", "yml", "rs",
    "java", "c", "cpp", "h", "go", "ps1",
];
/// Kinds nothing reads yet: they are refused by name.
const VIDEO_EXTENSIONS: [&str; 9] = [
    "avi", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "ogv", "webm",
];
/// A `.docx` is in the list too: it is taken only as the text
/// [`convert_upload`] made of it, under a `.txt` name.
const OFFICE_EXTENSIONS: [&str; 9] = [
    "doc", "docx", "docm", "ppt", "pptx", "pptm", "xls", "xlsx", "xlsm",
];

/// The image formats a provider is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageFormat {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/gif")]
    Gif,
}

impl ImageFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }
}

/// The bytes of an image. Shared, so that copies of an attachment (the
/// queue keeps and rewrites its items) do not copy megabytes. Serialized as
/// base64; never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageData(Arc<[u8]>);

impl ImageData {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes.into())
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn base64(&self) -> String {
        STANDARD.encode(&self.0)
    }

    /// `data:<mime>;base64,…`, as a provider takes an image.
    pub fn data_url(&self, format: ImageFormat) -> String {
        format!("data:{};base64,{}", format.mime(), self.base64())
    }
}

impl fmt::Debug for ImageData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ImageData({} bytes)", self.0.len())
    }
}

impl Serialize for ImageData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.base64())
    }
}

impl<'de> Deserialize<'de> for ImageData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map(Self::new)
            .map_err(|_| serde::de::Error::custom("image data is not base64"))
    }
}

/// A text file as it is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextFile {
    pub name: String,
    /// At most [`MAX_TEXT_CHARS`] characters.
    pub text: String,
    /// The file had more text than is kept.
    pub truncated: bool,
}

/// An image as it is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    pub name: String,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub data: ImageData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Upload {
    Text(TextFile),
    Image(ImageFile),
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The file name of the `X-Naru-File-Name` header: percent-decoded UTF-8,
/// without a folder, as one line without control characters, at most
/// [`MAX_NAME_CHARS`] characters. Only the name is taken from it; nothing
/// is ever opened by it.
pub fn decode_name(header: &str) -> Result<String, String> {
    let raw = header.trim().as_bytes();
    if raw.is_empty() || raw.len() > MAX_NAME_HEADER_BYTES {
        return Err(BAD_NAME.into());
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%' {
            let high = raw.get(index + 1).copied().and_then(hex);
            let low = raw.get(index + 2).copied().and_then(hex);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(BAD_NAME.into());
            };
            bytes.push((high << 4) | low);
            index += 3;
        } else {
            bytes.push(raw[index]);
            index += 1;
        }
    }
    let decoded = String::from_utf8(bytes).map_err(|_| BAD_NAME)?;
    let last = decoded.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = last
        .chars()
        .filter(|c| c.is_whitespace() || !excluded_control(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(BAD_NAME.into());
    }
    Ok(name)
}

/// The lower-case extension of a file name, without the dot.
fn extension(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

/// The image format the first bytes announce.
fn magic(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    let pair = bytes.get(at..at + 2)?;
    Some(u32::from(u16::from_be_bytes([pair[0], pair[1]])))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    let pair = bytes.get(at..at + 2)?;
    Some(u32::from(u16::from_le_bytes([pair[0], pair[1]])))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let triple = bytes.get(at..at + 3)?;
    Some(u32::from_le_bytes([triple[0], triple[1], triple[2], 0]))
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Signature, then the IHDR chunk: its length (13), its name, width, height.
    let header = bytes.get(8..24)?;
    if header[..8] != [0, 0, 0, 13, b'I', b'H', b'D', b'R'] {
        return None;
    }
    let width = u32::from_be_bytes(header[8..12].try_into().ok()?);
    let height = u32::from_be_bytes(header[12..16].try_into().ok()?);
    Some((width, height))
}

fn gif_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Signature, then the logical screen descriptor (7 bytes).
    if bytes.len() < 13 {
        return None;
    }
    Some((le16(bytes, 6)?, le16(bytes, 8)?))
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        // Any number of fill bytes may come before the marker.
        let mut marker = *bytes.get(at + 1)?;
        at += 2;
        while marker == 0xFF {
            marker = *bytes.get(at)?;
            at += 1;
        }
        match marker {
            // Markers without a segment.
            0x01 | 0xD0..=0xD7 => continue,
            // The image data or the end came before any frame header.
            0x00 | 0xD8 | 0xD9 | 0xDA => return None,
            _ => {}
        }
        let length = be16(bytes, at)? as usize;
        if length < 2 {
            return None;
        }
        // A frame header (SOF), which is not a table (DHT, JPG, DAC):
        // length, precision, height, width.
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return Some((be16(bytes, at + 5)?, be16(bytes, at + 3)?));
        }
        at += length;
    }
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // RIFF, size, WEBP, then the first chunk: its name, its size, its data.
    let data = 20;
    match bytes.get(12..16)? {
        // Lossy: frame tag (3 bytes), start code, 14 bits of width and height.
        b"VP8 " => {
            if bytes.get(data + 3..data + 6)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((
                le16(bytes, data + 6)? & 0x3FFF,
                le16(bytes, data + 8)? & 0x3FFF,
            ))
        }
        // Lossless: signature, then 14 bits of width - 1 and of height - 1.
        b"VP8L" => {
            if *bytes.get(data)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(bytes.get(data + 1..data + 5)?.try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // Extended: flags (4 bytes), then 24 bits of canvas width - 1 and
        // of canvas height - 1.
        b"VP8X" => Some((le24(bytes, data + 4)? + 1, le24(bytes, data + 7)? + 1)),
        _ => None,
    }
}

/// The format and the size (width, height) the head of an image states, or
/// `None` when the bytes are not an image this module knows or the head is
/// damaged.
pub fn image_info(bytes: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    let format = magic(bytes)?;
    let (width, height) = match format {
        ImageFormat::Png => png_size(bytes),
        ImageFormat::Jpeg => jpeg_size(bytes),
        ImageFormat::Gif => gif_size(bytes),
        ImageFormat::Webp => webp_size(bytes),
    }?;
    (width > 0 && height > 0).then_some((format, width, height))
}

fn text_file(name: String, bytes: &[u8]) -> Result<TextFile, String> {
    if bytes.len() > MAX_TEXT_FILE_BYTES {
        return Err(TEXT_TOO_LARGE.into());
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| NOT_TEXT)?;
    // A NUL is what binary data under a text name has and text does not.
    if text.contains('\0') {
        return Err(NOT_TEXT.into());
    }
    let cleaned = clean_text(text);
    if cleaned.trim().is_empty() {
        return Err(EMPTY.into());
    }
    let mut kept: String = cleaned.chars().take(MAX_TEXT_CHARS).collect();
    let truncated = kept.len() < cleaned.len();
    kept.shrink_to_fit();
    Ok(TextFile {
        name,
        text: kept,
        truncated,
    })
}

/// Decides what an uploaded file is and reads it. `name` is the cleaned
/// name ([`decode_name`]) and `content_type` the MIME type the browser gave
/// (it may be empty).
pub fn classify(name: &str, content_type: &str, bytes: Vec<u8>) -> Result<Upload, String> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(UPLOAD_TOO_LARGE.into());
    }
    if bytes.is_empty() {
        return Err(EMPTY.into());
    }
    let extension = extension(name);
    let extension = extension.as_deref();
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    // The bytes decide: an image is an image under any name.
    if magic(&bytes).is_some() {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(IMAGE_TOO_LARGE.into());
        }
        let (format, width, height) = image_info(&bytes).ok_or(IMAGE_DAMAGED)?;
        return Ok(Upload::Image(ImageFile {
            name: name.to_owned(),
            format,
            width,
            height,
            data: ImageData::new(bytes),
        }));
    }
    // Called an image without being one (an executable under an image
    // name, an image format that is not taken).
    if extension.is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension)) {
        return Err(NOT_AN_IMAGE.into());
    }
    // The MIME type of a text file is not looked at any further: browsers
    // name source files in many ways (`.ts` is `video/mp2t`).
    if extension.is_some_and(|extension| TEXT_EXTENSIONS.contains(&extension)) {
        if mime.starts_with("image/") {
            return Err(NOT_AN_IMAGE.into());
        }
        return text_file(name.to_owned(), &bytes).map(Upload::Text);
    }
    Err(UNSUPPORTED.into())
}

/// The legacy text-file checks for a Claude chat attachment.
pub(crate) fn claude_text_file(
    name: &str,
    content_type: &str,
    bytes: &[u8],
) -> Result<TextFile, String> {
    if bytes.len() > MAX_TEXT_FILE_BYTES {
        return Err(TEXT_TOO_LARGE.into());
    }
    match classify(name, content_type, bytes.to_vec()) {
        Ok(Upload::Text(text)) => Ok(text),
        Ok(Upload::Image(_)) => Err(IMAGE_UNSUPPORTED.into()),
        Err(error) if error == UNSUPPORTED => Err(CLAUDE_TEXT_ONLY.into()),
        Err(error) => Err(error),
    }
}

pub(crate) const CLAUDE_TEXT_ONLY: &str = "Claude에는 선택한 글·코드 파일만 첨부할 수 있습니다.";

/// Claude 첨부용 이미지 사전 검증(매직 바이트 PNG/JPEG/WEBP, <=5MiB, <=4096x4096, <=16MP).
pub(crate) fn validate_claude_image_upload(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<(crate::ai::claude_image::AllowedClaudeImageFormat, u32, u32), String> {
    if format == ImageFormat::Gif {
        return Err(
            crate::ai::claude_image::ClaudeImageError::UnsupportedFormat
                .user_message()
                .into(),
        );
    }
    crate::ai::claude_image::preflight_validate_bytes(bytes, Some(format.mime()))
        .map_err(|err| err.user_message().into())
}

/// What an upload for a conversation of the new agent runtime is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedKind {
    Text,
    Image {
        format: ImageFormat,
        width: u32,
        height: u32,
    },
    /// The model reads its text, page by page (`agent_rt::pdf`).
    Pdf,
}

/// An upload a conversation of the new agent runtime takes: its kind and
/// the MIME type its row gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub kind: StagedKind,
    pub mime_type: String,
}

impl Staged {
    /// `text`, `image` or `pdf`, as a screen is told.
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            StagedKind::Text => "text",
            StagedKind::Image { .. } => "image",
            StagedKind::Pdf => "pdf",
        }
    }
}

/// The kinds a conversation of the new agent runtime takes, as a screen is
/// told them. `docx`: a Word document is taken as the text extracted from
/// it, which is staged as a text file ([`convert_upload`]).
pub const STAGED_KINDS: [&str; 7] = ["text", "image", "pdf", "docx", "pptx", "xlsx", "hwpx"];

/// What became of an upload before it reached the shell core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conversion {
    /// The bytes are the file as it came.
    AsIs,
    /// The bytes are the plain UTF-8 text extracted from the Word document
    /// of this name ([`crate::docx_text`]); nothing else of it is kept.
    DocxText,
    /// The plain text of the slides in presentation order.
    PptxText,
    /// The stored cell values of the visible sheets in workbook order.
    XlsxText,
    /// Body paragraphs and tables in Hancom document order.
    HwpxText,
    /// Conversion failed. No archive bytes are retained.
    Refused(String),
}

/// Identifies Office documents selected as files using the decoded upload name.
pub fn document_conversion(name: &str, pasted: bool) -> Option<Conversion> {
    if pasted {
        return None;
    }
    let name = decode_name(name).ok()?;
    if crate::docx_text::is_docx_name(&name) {
        Some(Conversion::DocxText)
    } else if crate::pptx_text::is_pptx_name(&name) {
        Some(Conversion::PptxText)
    } else if crate::xlsx_text::is_xlsx_name(&name) {
        Some(Conversion::XlsxText)
    } else if crate::hwpx_text::is_hwpx_name(&name) {
        Some(Conversion::HwpxText)
    } else {
        None
    }
}

pub fn is_docx_upload(name: &str, pasted: bool) -> bool {
    document_conversion(name, pasted) == Some(Conversion::DocxText)
}

/// Turns a `.docx` upload into the text of its main document, before the
/// shell core sees it (and on the thread of the upload, not the core's).
/// The package itself is dropped here: neither it nor anything else of it
/// is staged, sent or kept. Any other upload is handed on as it came.
pub fn convert_upload(name: &str, pasted: bool, bytes: Vec<u8>) -> (Vec<u8>, Conversion) {
    let (result, conversion) = match document_conversion(name, pasted) {
        Some(Conversion::DocxText) => (crate::docx_text::extract_text(&bytes), Conversion::DocxText),
        Some(Conversion::PptxText) => (crate::pptx_text::extract_text(&bytes), Conversion::PptxText),
        Some(Conversion::XlsxText) => (crate::xlsx_text::extract_text(&bytes), Conversion::XlsxText),
        Some(Conversion::HwpxText) => (crate::hwpx_text::extract_text(&bytes), Conversion::HwpxText),
        _ => return (bytes, Conversion::AsIs),
    };
    drop(bytes);
    match result {
        Ok(text) => (text.into_bytes(), conversion),
        Err(reason) => (Vec::new(), Conversion::Refused(reason)),
    }
}

/// Whether a file begins as a PDF does. The mark may come after a little
/// of something else: readers look for it in the first kilobyte.
pub fn is_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    head.windows(5).any(|window| window == b"%PDF-")
}

/// Decides whether a conversation of the new agent runtime takes an
/// uploaded file (docs/CEF_R5_CONTEXT.md, 2.1). `name` is the cleaned name
/// ([`decode_name`]). An image is one by its bytes, under any name; every
/// other file by its extension, which it must have. A PDF has to begin as
/// one. A text file has to be UTF-8 without a NUL, which is what
/// `read_file` reads. Nothing of the file is changed or cut: the bytes are
/// kept as they came.
pub fn classify_staged(name: &str, content_type: &str, bytes: &[u8]) -> Result<Staged, String> {
    if bytes.len() > MAX_STAGED_BYTES {
        return Err(STAGED_TOO_LARGE.into());
    }
    if bytes.is_empty() {
        return Err(EMPTY.into());
    }
    let extension = extension(name);
    let extension = extension.as_deref().unwrap_or_default();
    if magic(bytes).is_some() {
        let (format, width, height) = image_info(bytes).ok_or(IMAGE_DAMAGED)?;
        return Ok(Staged {
            kind: StagedKind::Image {
                format,
                width,
                height,
            },
            mime_type: format.mime().into(),
        });
    }
    if IMAGE_EXTENSIONS.contains(&extension) {
        return Err(NOT_AN_IMAGE.into());
    }
    if extension == "pdf" {
        if !is_pdf(bytes) {
            return Err(NOT_A_PDF.into());
        }
        return Ok(Staged {
            kind: StagedKind::Pdf,
            mime_type: "application/pdf".into(),
        });
    }
    if extension == "hwp" {
        return Err("한글에서 .hwpx 형식으로 저장한 뒤 첨부해 주세요.".into());
    }
    if OFFICE_EXTENSIONS.contains(&extension) {
        return Err(OFFICE_NOT_YET.into());
    }
    if VIDEO_EXTENSIONS.contains(&extension) {
        return Err(VIDEO_NOT_YET.into());
    }
    if !STAGED_TEXT_EXTENSIONS.contains(&extension) {
        return Err(STAGED_UNSUPPORTED.into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| NOT_TEXT)?;
    if text.contains('\0') {
        return Err(NOT_TEXT.into());
    }
    // Browsers name source files in many ways (`.ts` is `video/mp2t`): a
    // type that says something else than text is not believed.
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let plain = mime.is_empty()
        || mime == "application/octet-stream"
        || mime.len() > 100
        || ["image/", "video/", "audio/", "font/"]
            .iter()
            .any(|other| mime.starts_with(other))
        || !mime
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/.+-".contains(&byte));
    Ok(Staged {
        kind: StagedKind::Text,
        mime_type: if plain { "text/plain".into() } else { mime },
    })
}

/// Small image files for the tests of this crate.
#[cfg(test)]
pub(crate) mod samples {
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        // Bit depth, colour type, compression, filter, interlace; CRC; IEND.
        bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(b"\x00\x00\x00\x00IEND\xaeB`\x82");
        bytes
    }

    pub(crate) fn jpeg(width: u16, height: u16) -> Vec<u8> {
        // SOI, an APP0 segment, a quantization table, then the frame header.
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        bytes.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        bytes.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01]);
        bytes.extend_from_slice(&[0xFF, 0xFF, 0xC2, 0x00, 0x0B, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
        bytes
    }

    pub(crate) fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0x3B]);
        bytes
    }

    fn riff(chunk: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(4 + 8 + data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(chunk);
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    pub(crate) fn webp_lossy(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0x10, 0x00, 0x00, 0x9D, 0x01, 0x2A];
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&height.to_le_bytes());
        riff(b"VP8 ", &data)
    }

    pub(crate) fn webp_lossless(width: u32, height: u32) -> Vec<u8> {
        let bits = (width - 1) | ((height - 1) << 14);
        let mut data = vec![0x2F];
        data.extend_from_slice(&bits.to_le_bytes());
        riff(b"VP8L", &data)
    }

    pub(crate) fn webp_extended(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 0];
        data.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        data.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        riff(b"VP8X", &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(upload: Result<Upload, String>) -> TextFile {
        match upload {
            Ok(Upload::Text(file)) => file,
            other => panic!("not a text file: {other:?}"),
        }
    }

    fn image(upload: Result<Upload, String>) -> ImageFile {
        match upload {
            Ok(Upload::Image(file)) => file,
            other => panic!("not an image: {other:?}"),
        }
    }

    #[test]
    fn the_name_header_is_percent_decoded_into_one_clean_file_name() {
        assert_eq!(decode_name("notes.txt").unwrap(), "notes.txt");
        assert_eq!(
            decode_name("%ED%95%9C%EA%B8%80%20%EB%A9%94%EB%AA%A8.md").unwrap(),
            "한글 메모.md"
        );
        // Only the last part of a path, without control characters.
        assert_eq!(
            decode_name("C%3A%5CUsers%5Cme%5Ca%0A%E2%80%AEb.txt").unwrap(),
            "a b.txt"
        );
        assert_eq!(
            decode_name("..%2F..%2Fetc%2Fpasswd.txt").unwrap(),
            "passwd.txt"
        );
        assert_eq!(
            decode_name(&"가".repeat(MAX_NAME_CHARS))
                .unwrap()
                .chars()
                .count(),
            MAX_NAME_CHARS
        );
        for bad in [
            "",
            "  ",
            "%",
            "%4",
            "%zz.txt",
            "%FF%FE.txt",
            "folder%2F",
            "%00%0A",
            &"a".repeat(MAX_NAME_CHARS + 1),
            &"%41".repeat(2_000),
        ] {
            assert_eq!(decode_name(bad).unwrap_err(), BAD_NAME, "{bad:?}");
        }
    }

    #[test]
    fn the_size_of_an_image_is_read_from_its_head() {
        let cases = [
            (samples::png(640, 480), ImageFormat::Png, 640, 480),
            (samples::png(70_000, 1), ImageFormat::Png, 70_000, 1),
            (samples::jpeg(1_920, 1_080), ImageFormat::Jpeg, 1_920, 1_080),
            (samples::gif(16, 9), ImageFormat::Gif, 16, 9),
            (samples::webp_lossy(320, 200), ImageFormat::Webp, 320, 200),
            (
                samples::webp_lossless(4_000, 3),
                ImageFormat::Webp,
                4_000,
                3,
            ),
            (
                samples::webp_extended(70_000, 512),
                ImageFormat::Webp,
                70_000,
                512,
            ),
        ];
        for (bytes, format, width, height) in cases {
            assert_eq!(image_info(&bytes), Some((format, width, height)));
            let file = image(classify("사진.bin", "", bytes.clone()));
            assert_eq!(
                (file.format, file.width, file.height, file.data.len()),
                (format, width, height, bytes.len())
            );
            assert_eq!(file.name, "사진.bin");
            assert_eq!(file.data.bytes(), bytes);
        }
        assert_eq!(ImageFormat::Jpeg.mime(), "image/jpeg");
        assert_eq!(
            serde_json::to_value(ImageFormat::Webp).unwrap(),
            serde_json::json!("image/webp")
        );
    }

    #[test]
    fn a_damaged_image_is_refused() {
        let mut no_header = samples::png(2, 2);
        no_header[12..16].copy_from_slice(b"IDAT");
        let mut no_frame = samples::jpeg(2, 2);
        // The frame header becomes the start of the image data.
        let frame = no_frame.iter().rposition(|byte| *byte == 0xC2).unwrap();
        no_frame[frame] = 0xDA;
        let mut no_start_code = samples::webp_lossy(2, 2);
        no_start_code[23] = 0;
        let mut unknown_chunk = samples::webp_lossy(2, 2);
        unknown_chunk[12..16].copy_from_slice(b"ALPH");
        let damaged = [
            samples::png(0, 5),
            samples::png(5, 0),
            samples::png(5, 5)[..20].to_vec(),
            no_header,
            samples::jpeg(0, 5),
            samples::jpeg(5, 5)[..24].to_vec(),
            vec![0xFF, 0xD8, 0xFF],
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00],
            no_frame,
            samples::gif(0, 0),
            samples::gif(5, 5)[..9].to_vec(),
            samples::webp_lossy(5, 5)[..27].to_vec(),
            no_start_code,
            unknown_chunk,
            samples::webp_lossless(5, 5)[..22].to_vec(),
            samples::webp_extended(5, 5)[..29].to_vec(),
        ];
        for bytes in damaged {
            assert_eq!(image_info(&bytes), None, "{bytes:?}");
            assert_eq!(
                classify("a.png", "image/png", bytes.clone()).unwrap_err(),
                IMAGE_DAMAGED,
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn extension_mime_and_first_bytes_decide_the_kind_and_the_bytes_win() {
        // The format is the one of the bytes, whatever the name and the
        // MIME type say.
        let file = image(classify("photo.jpg", "image/jpeg", samples::png(3, 4)));
        assert_eq!(file.format, ImageFormat::Png);
        let file = image(classify("notes.txt", "text/plain", samples::gif(3, 4)));
        assert_eq!(
            (file.format, file.width, file.height),
            (ImageFormat::Gif, 3, 4)
        );
        let file = image(classify("no extension", "", samples::jpeg(3, 4)));
        assert_eq!(file.format, ImageFormat::Jpeg);

        // What only claims to be an image is refused: an executable or a
        // text under an image name, an image format that is not taken.
        let executable = b"MZ\x90\x00\x03\x00\x00\x00".to_vec();
        for (name, mime, bytes) in [
            ("setup.png", "image/png", executable.clone()),
            ("setup.PNG", "", executable.clone()),
            ("words.jpeg", "image/jpeg", b"plain words".to_vec()),
            ("old.gif", "image/gif", b"GIF86a\x01\x00\x01\x00".to_vec()),
            ("notes.txt", "image/png", b"plain words".to_vec()),
            ("notes.txt", "IMAGE/PNG; q=1", b"plain words".to_vec()),
        ] {
            assert_eq!(
                classify(name, mime, bytes).unwrap_err(),
                NOT_AN_IMAGE,
                "{name} {mime}"
            );
        }

        // A text file is one by its extension and by what it holds.
        for name in TEXT_EXTENSIONS {
            let name = format!("file.{}", name.to_ascii_uppercase());
            assert_eq!(text(classify(&name, "", b"a = 1".to_vec())).text, "a = 1");
        }
        // Browsers name source files in many ways.
        for mime in ["video/mp2t", "application/octet-stream", "text/x-rust", ""] {
            assert_eq!(
                text(classify("main.ts", mime, b"let a;".to_vec())).name,
                "main.ts"
            );
        }
        assert_eq!(
            classify("setup.txt", "text/plain", executable.clone()).unwrap_err(),
            NOT_TEXT
        );
        for (name, mime) in [
            ("report.pdf", "application/pdf"),
            ("slides.pptx", ""),
            ("setup.exe", "application/x-msdownload"),
            ("README", "text/plain"),
            (".txt", "text/plain"),
            ("archive.txt.zip", "text/plain"),
            ("picture.bmp", "image/bmp"),
            ("picture.svg", "image/svg+xml"),
        ] {
            assert_eq!(
                classify(name, mime, b"%PDF-1.7 or anything".to_vec()).unwrap_err(),
                UNSUPPORTED,
                "{name}"
            );
        }
        assert_eq!(classify("a.txt", "", Vec::new()).unwrap_err(), EMPTY);
        assert_eq!(classify("a.png", "", Vec::new()).unwrap_err(), EMPTY);
    }

    #[test]
    fn a_text_file_is_utf8_cleaned_and_cut_at_the_attachment_bound() {
        let file = text(classify(
            "메모.md",
            "text/markdown",
            "\u{feff}첫 줄\r\n둘째\r셋째\u{202e}\u{7}\t끝\n"
                .as_bytes()
                .to_vec(),
        ));
        assert_eq!(file.text, "첫 줄\n둘째\n셋째\t끝\n");
        assert_eq!(file.name, "메모.md");
        assert!(!file.truncated);

        let exact = "가".repeat(MAX_TEXT_CHARS);
        let file = text(classify("a.txt", "", exact.clone().into_bytes()));
        assert!(!file.truncated && file.text == exact);
        let file = text(classify("a.txt", "", format!("{exact}나").into_bytes()));
        assert!(file.truncated);
        assert_eq!(file.text, exact);

        // Not UTF-8: another encoding, UTF-16 with its mark, a cut character.
        for bytes in [
            b"caf\xe9".to_vec(),
            b"\xff\xfea\x00b\x00".to_vec(),
            "가".as_bytes()[..2].to_vec(),
            b"text\x00with a NUL".to_vec(),
        ] {
            assert_eq!(
                classify("a.txt", "text/plain", bytes).unwrap_err(),
                NOT_TEXT
            );
        }
        for blank in ["\u{feff}", " \r\n\t ", "\u{1}\u{2}"] {
            assert_eq!(
                classify("a.txt", "", blank.as_bytes().to_vec()).unwrap_err(),
                EMPTY
            );
        }
    }

    #[test]
    fn one_megabyte_of_text_five_of_image_and_eight_of_upload_are_the_limits() {
        let file = text(classify("a.log", "", vec![b'a'; MAX_TEXT_FILE_BYTES]));
        assert!(file.truncated);
        assert_eq!(file.text.len(), MAX_TEXT_CHARS);
        assert_eq!(
            classify("a.log", "", vec![b'a'; MAX_TEXT_FILE_BYTES + 1]).unwrap_err(),
            TEXT_TOO_LARGE
        );

        let mut picture = samples::png(8, 8);
        picture.resize(MAX_IMAGE_BYTES, 0);
        assert_eq!(
            image(classify("a.png", "", picture.clone())).data.len(),
            MAX_IMAGE_BYTES
        );
        picture.push(0);
        assert_eq!(
            classify("a.png", "", picture.clone()).unwrap_err(),
            IMAGE_TOO_LARGE
        );

        picture.resize(MAX_UPLOAD_BYTES, 0);
        assert_eq!(
            classify("a.png", "", picture.clone()).unwrap_err(),
            IMAGE_TOO_LARGE
        );
        picture.push(0);
        assert_eq!(
            classify("a.png", "", picture).unwrap_err(),
            UPLOAD_TOO_LARGE
        );
        assert_eq!(
            classify("a.txt", "", vec![b'a'; MAX_UPLOAD_BYTES + 1]).unwrap_err(),
            UPLOAD_TOO_LARGE
        );
    }

    #[test]
    fn image_data_is_stored_as_base64_and_never_printed() {
        let data = ImageData::new(samples::gif(1, 1));
        let stored = serde_json::to_string(&data).unwrap();
        assert_eq!(stored, format!("\"{}\"", data.base64()));
        assert_eq!(serde_json::from_str::<ImageData>(&stored).unwrap(), data);
        assert!(serde_json::from_str::<ImageData>("\"not base64!\"").is_err());
        assert!(serde_json::from_str::<ImageData>("[71, 73, 70]").is_err());
        assert_eq!(format!("{data:?}"), "ImageData(14 bytes)");
        assert_eq!(
            data.data_url(ImageFormat::Gif),
            format!("data:image/gif;base64,{}", data.base64())
        );
        assert!(!data.is_empty());
    }

    #[test]
    fn a_staged_upload_is_an_image_by_its_bytes_and_anything_else_by_its_extension() {
        let png = samples::png(640, 480);
        let image = |format, width, height| StagedKind::Image {
            format,
            width,
            height,
        };
        for (name, bytes, kind, mime) in [
            (
                "a.png",
                &png[..],
                image(ImageFormat::Png, 640, 480),
                "image/png",
            ),
            // An image under any name.
            (
                "a.txt",
                &png[..],
                image(ImageFormat::Png, 640, 480),
                "image/png",
            ),
            (
                "a",
                &png[..],
                image(ImageFormat::Png, 640, 480),
                "image/png",
            ),
        ] {
            assert_eq!(
                classify_staged(name, "application/octet-stream", bytes),
                Ok(Staged {
                    kind,
                    mime_type: mime.into()
                }),
                "{name}"
            );
        }
        let jpeg = samples::jpeg(30, 20);
        assert_eq!(
            classify_staged("사진.JPG", "", &jpeg).unwrap().kind,
            image(ImageFormat::Jpeg, 30, 20)
        );
        // Every text and code extension, in any letter case, as it came.
        for extension in STAGED_TEXT_EXTENSIONS {
            let name = format!("파일.{}", extension.to_uppercase());
            let staged = classify_staged(&name, "", "한 줄\r\n둘째 줄".as_bytes()).unwrap();
            assert_eq!(staged.kind, StagedKind::Text, "{name}");
            assert_eq!(staged.kind_name(), "text");
            assert_eq!(staged.mime_type, "text/plain");
        }
        assert_eq!(STAGED_TEXT_EXTENSIONS.len(), 31);
        assert_eq!(STAGED_KINDS, ["text", "image", "pdf", "docx", "pptx", "xlsx", "hwpx"]);
        // A PDF by its name and its first bytes, whatever type the browser
        // gave it.
        for (name, bytes) in [
            ("보고서.pdf", &b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n1 0 obj"[..]),
            ("a.PDF", b"%PDF-2.0"),
            // Readers find the mark behind a little of something else.
            ("b.pdf", b"\xef\xbb\xbf\r\n%PDF-1.4"),
        ] {
            let staged = classify_staged(name, "text/plain", bytes).unwrap();
            assert_eq!(staged.kind, StagedKind::Pdf, "{name}");
            assert_eq!(staged.kind_name(), "pdf");
            assert_eq!(staged.mime_type, "application/pdf");
        }
        assert!(is_pdf(b"%PDF-1.7"));
        assert!(!is_pdf(b"%PDF"));
        assert!(!is_pdf(b""));
        let mut late = vec![b' '; 2_000];
        late.extend_from_slice(b"%PDF-1.7");
        assert!(!is_pdf(&late));
        // The type the browser gave is kept when it can be one of a text.
        for (given, kept) in [
            ("text/markdown", "text/markdown"),
            ("TEXT/CSV; charset=utf-8", "text/csv"),
            ("application/json", "application/json"),
            ("application/x-sh", "application/x-sh"),
            ("", "text/plain"),
            ("application/octet-stream", "text/plain"),
            ("video/mp2t", "text/plain"),
            ("image/png", "text/plain"),
            ("text/plain\"><script>", "text/plain"),
        ] {
            assert_eq!(
                classify_staged("a.ts", given, b"export {};")
                    .unwrap()
                    .mime_type,
                kept,
                "{given}"
            );
        }
        // A file of 32 MiB is taken whole: nothing of it is cut or changed.
        let big = vec![b'a'; MAX_STAGED_BYTES];
        assert_eq!(
            classify_staged("big.log", "", &big).unwrap().kind,
            StagedKind::Text
        );
        let mut bigger = big;
        bigger.push(b'a');
        assert_eq!(
            classify_staged("big.log", "", &bigger),
            Err(STAGED_TOO_LARGE.into())
        );
        for (name, bytes, reason) in [
            ("a.txt", &b""[..], EMPTY),
            ("a.pdf", &b"just text"[..], NOT_A_PDF),
            ("a.PDF", &b"PK\x03\x04"[..], NOT_A_PDF),
            // A PDF under a name that is none.
            ("a.bin", &b"%PDF-1.7"[..], STAGED_UNSUPPORTED),
            ("a.docx", &b"PK"[..], OFFICE_NOT_YET),
            ("a.xls", &b"x"[..], OFFICE_NOT_YET),
            ("a.pptx", &b"x"[..], OFFICE_NOT_YET),
            ("a.mp4", &b"x"[..], VIDEO_NOT_YET),
            ("a.webm", &b"x"[..], VIDEO_NOT_YET),
            ("a.zip", &b"PK"[..], STAGED_UNSUPPORTED),
            ("a.exe", &b"MZ"[..], STAGED_UNSUPPORTED),
            ("a.svg", &b"<svg/>"[..], STAGED_UNSUPPORTED),
            ("README", &b"text"[..], STAGED_UNSUPPORTED),
            (".env", &b"KEY=1"[..], STAGED_UNSUPPORTED),
            ("a.gif", &b"not a gif"[..], NOT_AN_IMAGE),
            ("a.txt", &b"a\0b"[..], NOT_TEXT),
            ("a.json", &b"\xff\xfe"[..], NOT_TEXT),
            ("a.png", &b"\x89PNG\r\n\x1a\nbroken"[..], IMAGE_DAMAGED),
        ] {
            assert_eq!(
                classify_staged(name, "", bytes),
                Err(reason.into()),
                "{name}"
            );
        }
        for name in ["a.docm", "a.xlsm", "a.pptm"] {
            assert_eq!(classify_staged(name, "", b"PK"), Err(OFFICE_NOT_YET.into()));
        }
        assert_eq!(STAGED_TOO_LARGE, "파일은 32MB까지 첨부할 수 있습니다.");
        assert_eq!(
            OFFICE_NOT_YET,
            "Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다."
        );
        assert_eq!(VIDEO_NOT_YET, "동영상은 아직 첨부할 수 없습니다.");
        assert_eq!(
            STAGED_UNSUPPORTED,
            "이미지, PDF, Word(.docx), PowerPoint(.pptx), Excel(.xlsx), 한글(.hwpx), 글·코드 파일을 첨부할 수 있습니다."
        );
    }

    #[test]
    fn docx_upload_is_converted_to_text_and_its_package_is_dropped() {
        use crate::docx_text::{samples, DOCX_DAMAGED};
        use zip::CompressionMethod;
        let package = samples::docx(&samples::paragraph("본문 글"), CompressionMethod::Deflated);
        // The name header as a page sends it.
        let header = "%EB%B3%B4%EA%B3%A0%EC%84%9C.DOCX";
        assert!(is_docx_upload(header, false));
        let (bytes, conversion) = convert_upload(header, false, package.clone());
        assert_eq!(conversion, Conversion::DocxText);
        assert_eq!(bytes, "본문 글".as_bytes());
        // What is staged of it is an ordinary text file.
        let staged = classify_staged("보고서.DOCX.txt", "text/plain", &bytes).unwrap();
        assert_eq!(staged.kind, StagedKind::Text);
        assert_eq!(staged.mime_type, "text/plain");

        let (bytes, conversion) = convert_upload("a.docx", false, b"PK\x03\x04broken".to_vec());
        assert!(bytes.is_empty());
        assert_eq!(conversion, Conversion::Refused(DOCX_DAMAGED.into()));

        // Other files, a pasted text and other Office files are handed on as
        // they came.
        for (name, pasted) in [
            ("a.docx", true),
            ("a.doc", false),
            ("a.docm", false),
            ("a.xlsm", false),
            ("a.xls", false),
            ("a.xlsx", true),
            ("a.txt", false),
            ("%", false),
        ] {
            assert!(!is_docx_upload(name, pasted), "{name}");
            let (bytes, conversion) = convert_upload(name, pasted, package.clone());
            assert!(bytes == package, "{name}");
            assert_eq!(conversion, Conversion::AsIs, "{name}");
        }
    }

    #[test]
    fn xlsx_upload_is_converted_to_its_cell_text_and_staged_as_plain_text() {
        use crate::xlsx_text::XLSX_DAMAGED;
        // A workbook is refused before staging when it is not one; the name
        // header decides the conversion, letter case aside.
        let (bytes, conversion) = convert_upload("%ED%91%9C.XLSX", false, b"PK\x03\x04broken".to_vec());
        assert!(bytes.is_empty());
        assert_eq!(conversion, Conversion::Refused(XLSX_DAMAGED.into()));
        let staged = classify_staged("표.xlsx.txt", "text/plain", "[시트 1: 값]\nA1: 가".as_bytes()).unwrap();
        assert_eq!((staged.kind, staged.mime_type.as_str()), (StagedKind::Text, "text/plain"));
        assert_eq!(document_conversion("표.xlsx", false), Some(Conversion::XlsxText));
        assert_eq!(document_conversion("표.xlsx", true), None);
    }
}
