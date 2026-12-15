//! `read_file`: text by lines, images and the text of a PDF
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4; docs/CEF_R5_CONTEXT.md, 2.4).

use super::{
    format_size, FileAccess, ImageLimits, ImageScaler, ScaledImage, Tool, ToolContext, ToolOutput,
    MAX_SCALED_INPUT_BYTES, MAX_SCALED_INPUT_PIXELS,
};
use crate::agent_rt::clock::short_id;
use crate::agent_rt::paths::{
    self, session_relative, FsSecurityError, OpenVerifiedError, ResolvedPath,
};
use crate::agent_rt::pdf::{self, PdfLimits};
use crate::agent_rt::permission::{has_ntfs_ads, is_protected_name, is_system_directory, FileOp};
use crate::agent_rt::session::TMP_DIR;
use crate::agent_rt::transcript::ContentPart;
use crate::file_attach::{image_info, ImageFormat, MAX_IMAGE_BYTES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// A file larger than this is not read without a range.
pub const MAX_FILE_SIZE_BYTES: u64 = 262_144;
/// The most text one call returns.
pub const DEFAULT_MAX_BYTES: usize = 36_864;
/// Lines are no longer counted beyond this much of a file.
const MAX_SCAN_BYTES: u64 = 64 * 1024 * 1024;

pub const OFFICE_UNSUPPORTED: &str = "Office files are not supported yet.";

const DESCRIPTION: &str = "Read a file. Text files are returned by lines: without a range the \
    whole file is read (files over 256 KiB need a range), and at most 36 KiB of text comes back \
    per call together with the offset to continue from. `offset` is the 1-based number of the \
    first line and `limit` the number of lines. Image files (JPEG, PNG, GIF, WebP) are returned \
    as images; a large one is scaled down first. PDF files are returned as the text of their \
    pages, each below a line `--- Page N ---`, and `offset` and `limit` count the lines of that \
    text. Relative paths starting with artifacts/, attachments/ or tmp/ belong to the session \
    folder; other relative paths are taken from the working directory.";

pub struct ReadFile;

fn extension(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether the first bytes are the signature of an image format a model
/// takes.
fn looks_like_image(head: &[u8]) -> bool {
    head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"GIF87a")
        || head.starts_with(b"GIF89a")
        || head.starts_with(b"\xff\xd8\xff")
        || (head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP")
}

fn image_extension(format: ImageFormat) -> &'static str {
    match format.mime() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        _ => "webp",
    }
}

fn read_head_and_rewind(file: &mut File) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(16);
    file.take(16).read_to_end(&mut head)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(head)
}

fn enforce_read_security(resolved: &ResolvedPath) -> Result<(), FsSecurityError> {
    for candidate in [&resolved.display, &resolved.real] {
        if has_ntfs_ads(candidate) {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "NTFS alternate data streams are not allowed.",
            });
        }
        if is_system_directory(candidate) {
            return Err(FsSecurityError::SystemDirectoryBlocked);
        }
        if candidate
            .file_name()
            .is_some_and(|name| is_protected_name(&name.to_string_lossy()))
        {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "Protected credential or vault files cannot be read.",
            });
        }
    }
    Ok(())
}

fn open_error(shown: &Path, error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("File not found: {}", shown.display()),
        io::ErrorKind::PermissionDenied => {
            format!("The file cannot be opened: {}", shown.display())
        }
        _ => format!("Could not read {}: {error}", shown.display()),
    }
}

fn not_text(shown: &Path) -> String {
    format!(
        "{} is not UTF-8 text and cannot be read as a text file.",
        shown.display()
    )
}

/// What a scaler made, when it is what it was asked for: an image by its
/// own bytes, within the limits.
fn checked(scaled: ScaledImage, limits: &ImageLimits) -> Result<ScaledImage, String> {
    let Some((format, width, height)) = image_info(&scaled.bytes) else {
        return Err("the smaller image is no image".into());
    };
    if !limits.fits(width, height, scaled.bytes.len())
        || scaled.original_width == 0
        || scaled.original_height == 0
    {
        return Err("the smaller image is still too large".into());
    }
    Ok(ScaledImage {
        mime_type: format.mime().into(),
        width,
        height,
        ..scaled
    })
}

/// The line a model is told about an image that is not shown in its own
/// size: what it was, what it is now, and how a place in the image it sees
/// becomes a place in the original.
fn dimension_note(scaled: &ScaledImage) -> String {
    let (original_width, original_height) = (scaled.original_width, scaled.original_height);
    if (scaled.width, scaled.height) == (original_width, original_height) {
        return format!(
            "[The image was encoded again to fit the size limit; its dimensions are unchanged \
             ({original_width}x{original_height}).]"
        );
    }
    // The longer side says it best: the shorter one was rounded to whole
    // pixels of far fewer.
    let factor = if original_width >= original_height {
        f64::from(original_width) / f64::from(scaled.width.max(1))
    } else {
        f64::from(original_height) / f64::from(scaled.height.max(1))
    };
    format!(
        "[The image was scaled down: original {original_width}x{original_height}, shown {}x{}. \
         Multiply coordinates in the shown image by {factor:.3} to get coordinates in the original.]",
        scaled.width, scaled.height,
    )
}

fn read_image(
    mut file: File,
    shown: &Path,
    real: &Path,
    size: u64,
    context: &ToolContext<'_>,
) -> Result<ToolOutput, String> {
    // What a provider takes of an image nobody made smaller.
    let limit = MAX_IMAGE_BYTES as u64;
    let too_large = || {
        format!(
            "The image is too large ({}; the limit is {}) and cannot be made smaller here.",
            format_size(size),
            format_size(limit)
        )
    };
    let scaler: Option<&dyn ImageScaler> = context.image_scaler;
    // An image that could never be made small enough is not read at all.
    if size > limit && scaler.is_none() {
        return Err(too_large());
    }
    if size > MAX_SCALED_INPUT_BYTES {
        return Err(format!(
            "The image is too large to be made smaller ({}; the limit is {}).",
            format_size(size),
            format_size(MAX_SCALED_INPUT_BYTES)
        ));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut file)
        .take(MAX_SCALED_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| open_error(shown, &error))?;
    drop(file);
    if bytes.len() as u64 > MAX_SCALED_INPUT_BYTES {
        return Err(format!(
            "The image is too large to be made smaller ({}; the limit is {}).",
            format_size(bytes.len() as u64),
            format_size(MAX_SCALED_INPUT_BYTES)
        ));
    }
    let Some((format, width, height)) = image_info(&bytes) else {
        return Err(format!(
            "{} looks like an image but its size cannot be read; the file may be damaged.",
            shown.display()
        ));
    };
    let tmp_file = |extension: &str, bytes: &[u8]| -> Result<String, String> {
        use std::io::Write as _;
        let relative = format!("{TMP_DIR}/read-file-{}.{extension}", short_id(context.ids));
        let tmp_dir = context.session_dir.join(TMP_DIR);
        let _dir_guard = paths::ensure_verified_dir_chain(&tmp_dir)
            .map_err(|error| format!("Could not keep a copy of the image: {error:?}"))?;
        let dest = context.session_dir.join(&relative);
        let mut out = paths::open_verified_no_reparse(&dest, true, true)
            .map_err(|error| format!("Could not keep a copy of the image: {error}"))?;
        out.write_all(bytes)
            .and_then(|()| out.sync_all())
            .map_err(|error| format!("Could not keep a copy of the image: {error}"))?;
        Ok(relative)
    };
    // With a scaler an image goes to the model no larger than the model
    // takes it (docs/CEF_R5_CONTEXT.md, 2.4); without one it stays as it is.
    let limits = ImageLimits::MODEL;
    let scale_started = std::time::Instant::now();
    let scaled = match scaler {
        Some(scaler) if !limits.fits(width, height, bytes.len()) => Some(
            if u64::from(width) * u64::from(height) > MAX_SCALED_INPUT_PIXELS {
                Err(String::from("it has too many pixels"))
            } else {
                scaler
                    .scale(&bytes, format.mime(), &limits, context.cancel)
                    .and_then(|scaled| checked(scaled, &limits))
            },
        ),
        _ => None,
    };
    // How long the scaler took, and why it gave nothing: for whoever looks
    // at the row, not for the model.
    let scale_ms = scaled
        .as_ref()
        .map(|_| scale_started.elapsed().as_millis() as u64);
    let scale_error = scaled
        .as_ref()
        .and_then(|outcome| outcome.as_ref().err().cloned());
    let (relative, mime, shown_size, bytes_len, scaled) = match scaled {
        Some(Ok(scaled)) => {
            let format = image_info(&scaled.bytes).map_or(format, |(format, ..)| format);
            let relative = tmp_file(image_extension(format), &scaled.bytes)?;
            let size = (scaled.width, scaled.height);
            (
                relative,
                format.mime(),
                size,
                scaled.bytes.len(),
                Some(scaled),
            )
        }
        Some(Err(reason)) if bytes.len() as u64 > limit => {
            return Err(format!(
                "The image is too large ({}; the limit is {}) and could not be made smaller: \
                 {reason}.",
                format_size(size),
                format_size(limit)
            ));
        }
        // Not made smaller, but small enough for a provider as it is.
        Some(Err(_)) | None => {
            if bytes.len() as u64 > limit {
                return Err(too_large());
            }
            // A row names images by a path inside the session folder; an
            // image from anywhere else is copied into `tmp`.
            let relative = match session_relative(real, context.session_dir) {
                Some(relative) => relative,
                None => tmp_file(image_extension(format), &bytes)?,
            };
            (relative, format.mime(), (width, height), bytes.len(), None)
        }
    };
    let mut note = format!(
        "Read image file [{mime}] {}x{}, {}.",
        shown_size.0,
        shown_size.1,
        format_size(bytes_len as u64)
    );
    let mut image = json!({
        "path": relative, "mimeType": mime, "width": shown_size.0, "height": shown_size.1,
    });
    if let Some(scaled) = &scaled {
        note.push('\n');
        note.push_str(&dimension_note(scaled));
        image["scaled"] = json!(true);
        image["originalWidth"] = json!(scaled.original_width);
        image["originalHeight"] = json!(scaled.original_height);
        image["originalBytes"] = json!(bytes.len());
    }
    Ok(ToolOutput {
        content: vec![
            ContentPart::text(note),
            ContentPart::Image {
                path: relative.clone(),
                mime_type: mime.to_owned(),
            },
        ],
        details: {
            let mut details = json!({"path": shown.to_string_lossy(), "image": image});
            if let Some(ms) = scale_ms {
                details["scaleMs"] = json!(ms);
            }
            if let Some(reason) = scale_error {
                details["scaleError"] = json!(reason);
            }
            details
        },
        is_error: false,
        terminate: false,
    })
}

struct Selection {
    /// The lines that were taken, without their line ends.
    text: String,
    first: u64,
    last: u64,
    /// The number of lines of the file; `None` when the file was too long
    /// to count.
    total: Option<u64>,
    /// Only the beginning of line `first` fits one call.
    cut_line: bool,
}

/// Takes the lines `offset..offset + limit` as far as they fit one call.
fn select_lines(
    reader: impl Read,
    shown: &Path,
    offset: u64,
    limit: Option<u64>,
) -> Result<Selection, String> {
    let mut reader = BufReader::new(reader);
    let mut text = String::new();
    let mut line = Vec::new();
    let mut number = 0u64;
    let mut last = 0u64;
    let mut scanned = 0u64;
    let mut full = false;
    let mut cut_line = false;
    let mut counted = true;
    let end = limit.map(|limit| offset.saturating_add(limit));
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| open_error(shown, &error))?;
        if read == 0 {
            break;
        }
        scanned += read as u64;
        number += 1;
        let wanted = number >= offset && end.is_none_or(|end| number < end);
        if wanted && !full {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let mut content = std::str::from_utf8(&line).map_err(|_| not_text(shown))?;
            if number == 1 {
                content = content.strip_prefix('\u{feff}').unwrap_or(content);
            }
            if content.contains('\0') {
                return Err(not_text(shown));
            }
            let separator = usize::from(!text.is_empty());
            if text.len() + separator + content.len() > DEFAULT_MAX_BYTES {
                full = true;
                if text.is_empty() {
                    // One line alone is more than a call returns.
                    text.push_str(super::prefix_at_boundary(content, DEFAULT_MAX_BYTES));
                    last = number;
                    cut_line = true;
                }
            } else {
                if separator == 1 {
                    text.push('\n');
                }
                text.push_str(content);
                last = number;
            }
        }
        // Past the wanted lines only the count is left to find out.
        if (full || !wanted) && number >= offset && scanned > MAX_SCAN_BYTES {
            counted = false;
            break;
        }
    }
    Ok(Selection {
        text,
        first: offset,
        last,
        total: counted.then_some(number),
        cut_line,
    })
}

fn read_text(
    file: File,
    shown: &Path,
    size: u64,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<ToolOutput, String> {
    if offset.is_none() && limit.is_none() && size > MAX_FILE_SIZE_BYTES {
        return Err(format!(
            "The file is too large to read at once ({}; the limit is {}). Read it in parts \
             with offset and limit.",
            format_size(size),
            format_size(MAX_FILE_SIZE_BYTES)
        ));
    }
    let first = offset.unwrap_or(1);
    lines_output(select_lines(file, shown, first, limit)?, shown, first)
}

/// The result for the lines that were taken of a text.
fn lines_output(selection: Selection, shown: &Path, first: u64) -> Result<ToolOutput, String> {
    if selection.last == 0 {
        return match selection.total {
            Some(0) => Ok(ToolOutput::text("[The file is empty.]")
                .with_details(json!({"path": shown.to_string_lossy(), "totalLines": 0}))),
            Some(total) if first > total => Err(format!(
                "Offset {first} is beyond the end of the file ({total} lines)."
            )),
            // A range of no lines.
            _ => Ok(ToolOutput::text("[No lines in this range.]")
                .with_details(json!({"path": shown.to_string_lossy()}))),
        };
    }
    // Whether the file goes on after what is shown, for whatever reason:
    // the range ended, or a call returns no more text than this.
    let more = selection.cut_line || selection.total.is_none_or(|total| selection.last < total);
    let mut text = selection.text;
    if more {
        let range = if selection.cut_line {
            format!(
                "Line {} is longer than {}; only its beginning is shown.",
                selection.last,
                format_size(DEFAULT_MAX_BYTES as u64)
            )
        } else {
            match selection.total {
                Some(total) => format!(
                    "Showing lines {}-{} of {total}.",
                    selection.first, selection.last
                ),
                None => format!("Showing lines {}-{}.", selection.first, selection.last),
            }
        };
        text.push_str(&format!(
            "\n\n[{range} Use offset={} to continue.]",
            selection.last + 1
        ));
    }
    let mut details = json!({
        "path": shown.to_string_lossy(),
        "firstLine": selection.first,
        "lastLine": selection.last,
        "truncated": more,
    });
    if let Some(total) = selection.total {
        details["totalLines"] = json!(total);
    }
    Ok(ToolOutput::text(text).with_details(details))
}

/// Where the text of a PDF is kept between the calls that read it part by
/// part: `tmp\read-file-pdf-<key>.txt` in the session folder. The key is
/// of the file as it is now, so a file that changed is read again.
fn pdf_cache(real: &Path, metadata: &fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(real.to_string_lossy().as_bytes());
    hasher.update([0]);
    hasher.update(metadata.len().to_le_bytes());
    hasher.update(modified.to_le_bytes());
    let key: String = hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{TMP_DIR}/read-file-pdf-{key}.txt")
}

/// The text of a PDF, page after page, by lines like a text file. The file
/// is parsed once: the calls that go on with `offset` read what the first
/// one kept.
fn read_pdf(
    shown: &Path,
    real: &Path,
    metadata: &fs::Metadata,
    offset: Option<u64>,
    limit: Option<u64>,
    context: &ToolContext<'_>,
) -> Result<ToolOutput, String> {
    let cache = context.session_dir.join(pdf_cache(real, metadata));
    let started = std::time::Instant::now();
        let (text, facts) = match paths::open_verified_no_reparse_io(&cache, false, false)
            .ok()
            .and_then(|mut cached_file| {
                let mut text = String::new();
                cached_file.read_to_string(&mut text).ok().map(|_| text)
            }) {
            Some(text) => (text, json!({"cached": true})),
            None => {
                let read = pdf::read_pdf(real, &PdfLimits::default(), Some(context.cancel))
                    .map_err(|error| error.to_string())?;
                // Without the copy the next call parses the file again.
                if let Ok(_tmp_guard) =
                    paths::ensure_verified_dir_chain(&context.session_dir.join(TMP_DIR))
                {
                    if let Ok(mut out) = paths::open_verified_no_reparse_io(&cache, true, true) {
                        use std::io::Write as _;
                        let _ = out
                            .write_all(read.text.as_bytes())
                            .and_then(|()| out.sync_all());
                    }
                }
                let facts = json!({
                    "pages": read.pages, "pagesRead": read.pages_read,
                    "pagesFailed": read.pages_failed, "noText": read.no_text, "cut": read.cut,
                });
                (read.text, facts)
            }
        };
    let first = offset.unwrap_or(1);
    let selection = select_lines(text.as_bytes(), shown, first, limit)?;
    let mut output = lines_output(selection, shown, first)?;
    if let Value::Object(details) = &mut output.details {
        details.insert("pdf".into(), facts);
        // How long the text took, for whoever looks at the row.
        details.insert("pdfMs".into(), json!(started.elapsed().as_millis() as u64));
    }
    Ok(output)
}

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string", "minLength": 1,
                    "description": "The file to read."
                },
                "offset": {
                    "type": "integer", "minimum": 1,
                    "description": "The 1-based number of the first line to read."
                },
                "limit": {
                    "type": "integer", "minimum": 1,
                    "description": "The number of lines to read."
                }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments["path"].as_str().map(str::to_owned)
    }

    fn file_access(&self, arguments: &Value) -> Option<FileAccess> {
        arguments["path"].as_str().map(|path| FileAccess {
            op: FileOp::Read,
            path: path.to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let raw = arguments["path"].as_str().unwrap_or_default();
        let resolved = paths::resolve_checked(raw, context.session_dir, context.cwd, context.home)
            .map_err(|error| error.to_string())?;
        enforce_read_security(&resolved).map_err(|error| error.to_string())?;
        let shown = resolved.display.as_path();
        let mut file = match paths::open_verified_no_reparse_io(&resolved.real, false, false) {
            Ok(file) => file,
            Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::IsADirectory => {
                return Err(format!("{} is a folder, not a file.", shown.display()));
            }
            Err(OpenVerifiedError::Io(error)) => return Err(open_error(shown, &error)),
        };
        let metadata = file.metadata().map_err(|error| open_error(shown, &error))?;
        if metadata.is_dir() {
            return Err(format!("{} is a folder, not a file.", shown.display()));
        }
        let extension = extension(shown);
        if matches!(
            extension.as_str(),
            "docx" | "pptx" | "xlsx" | "xlsm" | "doc" | "ppt" | "xls"
        ) {
            return Err(OFFICE_UNSUPPORTED.into());
        }
        let head = read_head_and_rewind(&mut file).map_err(|error| open_error(shown, &error))?;
        if looks_like_image(&head) {
            return read_image(file, shown, &resolved.real, metadata.len(), context);
        }
        // A PDF by its name or by how it begins: acquire a write/delete-exclusive
        // (`FILE_SHARE_READ` only) verified handle BEFORE dropping `file` and hold it
        // across the helper execution so no process can swap or mutate the PDF mid-parse.
        if extension == "pdf" || head.starts_with(b"%PDF-") {
            let initial_id =
                paths::file_handle_identity(&file).map_err(|error| error.to_string())?;
            let pinned = match paths::open_verified_read_pinned_io(&resolved.real) {
                Ok(pinned) => {
                    let pinned_id =
                        paths::file_handle_identity(&pinned).map_err(|error| error.to_string())?;
                    if pinned_id != initial_id {
                        return Err(FsSecurityError::HandleIdentityMismatch.to_string());
                    }
                    drop(file);
                    pinned
                }
                Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
                // If another reader/writer already holds a write share on the file, keep `file`
                // itself alive across parsing and re-verify handle + path identity afterwards.
                Err(OpenVerifiedError::Io(_)) => file,
            };
            paths::verify_no_reparse_chain(&resolved.real).map_err(|error| error.to_string())?;
            let output = read_pdf(
                shown,
                &resolved.real,
                &metadata,
                arguments["offset"].as_u64(),
                arguments["limit"].as_u64(),
                context,
            );
            let post_check = paths::open_verified_no_reparse_io(&resolved.real, false, false)
                .map_err(|err| match err {
                    OpenVerifiedError::Security(sec) => sec.to_string(),
                    OpenVerifiedError::Io(io_err) => open_error(shown, &io_err),
                })?;
            let post_id =
                paths::file_handle_identity(&post_check).map_err(|error| error.to_string())?;
            drop(pinned);
            if post_id != initial_id {
                return Err(FsSecurityError::HandleIdentityMismatch.to_string());
            }
            return output;
        }
        read_text(
            file,
            shown,
            metadata.len(),
            arguments["offset"].as_u64(),
            arguments["limit"].as_u64(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::testing::{text_of, Bench};
    use crate::file_attach::samples;

    fn read(bench: &Bench, arguments: Value) -> Result<ToolOutput, String> {
        bench.run(&ReadFile, arguments)
    }

    #[test]
    fn a_small_text_file_is_returned_whole_without_its_bom_and_carriage_returns() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("a.txt"), "\u{feff}첫 줄\r\n둘째 줄\r\n").unwrap();
        let output = read(&bench, json!({"path": "a.txt"})).unwrap();
        assert_eq!(text_of(&output), "첫 줄\n둘째 줄");
        assert!(!output.is_error);
        assert_eq!(output.details["totalLines"], 2);
        assert_eq!(output.details["truncated"], false);
        // A session path and an absolute path name the same kind of file.
        fs::write(bench.session.join("artifacts").join("n.txt"), "x").unwrap();
        assert_eq!(
            text_of(&read(&bench, json!({"path": "artifacts/n.txt"})).unwrap()),
            "x"
        );
        let absolute = bench.cwd.join("a.txt");
        assert_eq!(
            text_of(&read(&bench, json!({"path": absolute.to_str().unwrap()})).unwrap()),
            "첫 줄\n둘째 줄"
        );
        fs::write(bench.cwd.join("empty.txt"), "").unwrap();
        assert_eq!(
            text_of(&read(&bench, json!({"path": "empty.txt"})).unwrap()),
            "[The file is empty.]"
        );
    }

    #[test]
    fn a_range_selects_lines_and_says_where_to_go_on() {
        let bench = Bench::new();
        let body: String = (1..=10).map(|n| format!("line {n}\n")).collect();
        fs::write(bench.cwd.join("ten.txt"), &body).unwrap();
        let output = read(&bench, json!({"path": "ten.txt", "offset": 3, "limit": 2})).unwrap();
        assert_eq!(
            text_of(&output),
            "line 3\nline 4\n\n[Showing lines 3-4 of 10. Use offset=5 to continue.]"
        );
        assert_eq!(output.details["firstLine"], 3);
        assert_eq!(output.details["lastLine"], 4);
        // Up to the end: nothing is left to continue with.
        assert_eq!(
            text_of(&read(&bench, json!({"path": "ten.txt", "offset": 9})).unwrap()),
            "line 9\nline 10"
        );
        assert_eq!(
            text_of(&read(&bench, json!({"path": "ten.txt", "offset": 9, "limit": 50})).unwrap()),
            "line 9\nline 10"
        );
        assert_eq!(
            read(&bench, json!({"path": "ten.txt", "offset": 11})).unwrap_err(),
            "Offset 11 is beyond the end of the file (10 lines)."
        );
        assert_eq!(
            read(&bench, json!({"path": "ten.txt", "offset": 0})).unwrap_err(),
            "Invalid arguments for tool \"read_file\": offset: must be at least 1"
        );
    }

    #[test]
    fn at_most_36_kib_come_back_and_a_large_file_needs_a_range() {
        let bench = Bench::new();
        // 100 bytes a line.
        let line = format!("{}\n", "x".repeat(99));
        let body = line.repeat(1_000);
        fs::write(bench.cwd.join("big.txt"), &body).unwrap();
        let output = read(&bench, json!({"path": "big.txt"})).unwrap();
        let text = text_of(&output);
        let (shown, note) = text.split_once("\n\n[").unwrap();
        // 368 lines of 99 bytes with 367 line feeds are 36,799 bytes.
        assert_eq!(shown.lines().count(), 368);
        assert!(shown.len() <= DEFAULT_MAX_BYTES);
        assert_eq!(
            note,
            "Showing lines 1-368 of 1000. Use offset=369 to continue.]"
        );
        assert_eq!(output.details["truncated"], true);

        fs::write(bench.cwd.join("huge.txt"), line.repeat(3_000)).unwrap();
        assert_eq!(
            read(&bench, json!({"path": "huge.txt"})).unwrap_err(),
            "The file is too large to read at once (293.0 KiB; the limit is 256.0 KiB). Read \
             it in parts with offset and limit."
        );
        let part = read(
            &bench,
            json!({"path": "huge.txt", "offset": 2_999, "limit": 5}),
        )
        .unwrap();
        assert_eq!(text_of(&part).lines().count(), 2);

        // One line that is longer than a call returns.
        fs::write(
            bench.cwd.join("long.txt"),
            format!("{}\nnext\n", "가".repeat(20_000)),
        )
        .unwrap();
        let output = read(&bench, json!({"path": "long.txt"})).unwrap();
        let text = text_of(&output);
        let (shown, note) = text.split_once("\n\n[").unwrap();
        assert_eq!(shown.len(), DEFAULT_MAX_BYTES);
        assert_eq!(
            note,
            "Line 1 is longer than 36.0 KiB; only its beginning is shown. Use offset=2 to continue.]"
        );
    }

    #[test]
    fn files_that_are_not_text_and_missing_files_are_errors() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("latin1.txt"), b"caf\xe9\n").unwrap();
        assert!(read(&bench, json!({"path": "latin1.txt"}))
            .unwrap_err()
            .ends_with("is not UTF-8 text and cannot be read as a text file."));
        fs::write(bench.cwd.join("binary.bin"), b"ab\0cd\n").unwrap();
        assert!(read(&bench, json!({"path": "binary.bin"})).is_err());
        assert_eq!(
            read(&bench, json!({"path": "missing.txt"})).unwrap_err(),
            format!(
                "File not found: {}",
                bench.cwd.join("missing.txt").display()
            )
        );
        assert!(read(&bench, json!({"path": "."}))
            .unwrap_err()
            .ends_with("is a folder, not a file."));
        for (name, expected) in [
            ("a.docx", OFFICE_UNSUPPORTED),
            ("a.xlsx", OFFICE_UNSUPPORTED),
            ("a.pptx", OFFICE_UNSUPPORTED),
        ] {
            fs::write(bench.cwd.join(name), b"x").unwrap();
            assert_eq!(read(&bench, json!({"path": name})).unwrap_err(), expected);
        }
        assert_eq!(
            read(&bench, json!({"path": "memory/USER.md"})).unwrap_err(),
            "Memory is not available yet."
        );
        assert_eq!(
            read(&bench, json!({"path": "tmp/../../x.txt"})).unwrap_err(),
            "Path \"tmp/../../x.txt\" escapes the session directory"
        );
    }

    #[test]
    fn an_image_is_returned_as_an_image_of_the_session_folder() {
        let bench = Bench::new();
        // Inside the session folder the file itself is named.
        let png = samples::png(3, 2);
        fs::write(bench.session.join("attachments").join("in.png"), &png).unwrap();
        let output = read(&bench, json!({"path": "attachments/in.png"})).unwrap();
        assert_eq!(
            output.content[1],
            ContentPart::Image {
                path: "attachments/in.png".into(),
                mime_type: "image/png".into()
            }
        );
        assert!(text_of(&output).starts_with("Read image file [image/png] 3x2, "));
        assert_eq!(output.details["image"]["width"], 3);

        // From anywhere else a copy is kept in `tmp`.
        fs::write(bench.cwd.join("photo.dat"), &png).unwrap();
        let output = read(&bench, json!({"path": "photo.dat"})).unwrap();
        assert_eq!(
            output.content[1],
            ContentPart::Image {
                path: "tmp/read-file-id1.png".into(),
                mime_type: "image/png".into()
            }
        );
        assert_eq!(
            fs::read(bench.session.join("tmp").join("read-file-id1.png")).unwrap(),
            png
        );

        // Without a way to make it smaller an image over the limit is an
        // error.
        let mut large = png.clone();
        large.resize(MAX_IMAGE_BYTES + 1, 0);
        fs::write(bench.cwd.join("large.png"), &large).unwrap();
        assert_eq!(
            read(&bench, json!({"path": "large.png"})).unwrap_err(),
            "The image is too large (5.0 MiB; the limit is 5.0 MiB) and cannot be made smaller here."
        );
        // A file that only begins like an image.
        fs::write(bench.cwd.join("broken.png"), b"\x89PNG\r\n\x1a\nxx").unwrap();
        assert!(read(&bench, json!({"path": "broken.png"}))
            .unwrap_err()
            .contains("may be damaged"));
    }

    /// A scaler that answers every image with `made` and counts its calls.
    struct Shrink {
        made: Result<ScaledImage, String>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Shrink {
        fn to(bytes: Vec<u8>, original: (u32, u32)) -> Self {
            Self {
                made: Ok(ScaledImage {
                    bytes,
                    // What the bytes are decides, not what the scaler says.
                    mime_type: "image/png".into(),
                    width: 1,
                    height: 1,
                    original_width: original.0,
                    original_height: original.1,
                }),
                calls: Default::default(),
            }
        }

        fn failing(reason: &str) -> Self {
            Self {
                made: Err(reason.into()),
                calls: Default::default(),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::Acquire)
        }
    }

    impl ImageScaler for Shrink {
        fn scale(
            &self,
            _: &[u8],
            mime: &str,
            limits: &ImageLimits,
            _: &crate::agent_rt::clock::CancelToken,
        ) -> Result<ScaledImage, String> {
            assert!(mime.starts_with("image/"));
            assert_eq!(*limits, ImageLimits::MODEL);
            self.calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.made.clone()
        }
    }

    fn read_with(bench: &Bench, scaler: &Shrink, path: &str) -> Result<ToolOutput, String> {
        let mut context = bench.context();
        context.image_scaler = Some(scaler);
        ReadFile.execute(&json!({"path": path}), &context)
    }

    #[test]
    fn a_host_that_can_scale_images_gets_those_a_model_would_not_take() {
        let bench = Bench::new();
        // Wider and higher than a model takes, however few bytes it has.
        fs::write(bench.cwd.join("wide.png"), samples::png(8_000, 6_000)).unwrap();
        let scaler = Shrink::to(samples::jpeg(2_000, 1_500), (8_000, 6_000));
        let output = read_with(&bench, &scaler, "wide.png").unwrap();
        assert_eq!(scaler.calls(), 1);
        assert_eq!(
            output.content[1],
            ContentPart::Image {
                path: "tmp/read-file-id1.jpg".into(),
                mime_type: "image/jpeg".into()
            }
        );
        let small = samples::jpeg(2_000, 1_500);
        assert_eq!(
            text_of(&output),
            format!(
                "Read image file [image/jpeg] 2000x1500, {} bytes.\n[The image was scaled down: \
                 original 8000x6000, shown 2000x1500. Multiply coordinates in the shown image by \
                 4.000 to get coordinates in the original.]",
                small.len()
            )
        );
        assert_eq!(
            output.details["image"],
            json!({"path": "tmp/read-file-id1.jpg", "mimeType": "image/jpeg", "width": 2000,
                "height": 1500, "scaled": true, "originalWidth": 8000, "originalHeight": 6000,
                "originalBytes": samples::png(8_000, 6_000).len()})
        );
        assert_eq!(
            fs::read(bench.session.join("tmp").join("read-file-id1.jpg")).unwrap(),
            small
        );

        // Too many bytes for a model at a size it takes: encoded again.
        let mut heavy = samples::png(1_000, 800);
        heavy.resize(ImageLimits::MODEL.max_bytes + 1, 0);
        fs::write(bench.cwd.join("heavy.png"), &heavy).unwrap();
        let scaler = Shrink::to(samples::jpeg(1_000, 800), (1_000, 800));
        let output = read_with(&bench, &scaler, "heavy.png").unwrap();
        assert!(
            text_of(&output).ends_with(
                "[The image was encoded again to fit the size limit; its dimensions are \
                 unchanged (1000x800).]"
            ),
            "{}",
            text_of(&output)
        );

        // An image a model takes as it is never reaches the scaler.
        fs::write(
            bench.session.join("attachments").join("ok.png"),
            samples::png(2_000, 2_000),
        )
        .unwrap();
        let scaler = Shrink::failing("never asked");
        let output = read_with(&bench, &scaler, "attachments/ok.png").unwrap();
        assert_eq!(scaler.calls(), 0);
        assert_eq!(
            output.content[1],
            ContentPart::Image {
                path: "attachments/ok.png".into(),
                mime_type: "image/png".into()
            }
        );
        assert_eq!(
            output.details["image"],
            json!({"path": "attachments/ok.png", "mimeType": "image/png", "width": 2000,
                "height": 2000})
        );
    }

    #[test]
    fn an_image_that_cannot_be_scaled_stays_as_it_is_while_a_provider_takes_it() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("wide.png"), samples::png(8_000, 6_000)).unwrap();
        // The scaler fails, answers with something that is no image, or
        // with an image that is still too large: the file goes as it is.
        for scaler in [
            Shrink::failing("the browser that scales images did not answer"),
            Shrink::to(b"not an image".to_vec(), (8_000, 6_000)),
            Shrink::to(samples::jpeg(3_000, 1_500), (8_000, 6_000)),
            Shrink::to(samples::jpeg(2_000, 1_500), (0, 0)),
        ] {
            let output = read_with(&bench, &scaler, "wide.png").unwrap();
            assert_eq!(scaler.calls(), 1);
            assert!(
                text_of(&output).starts_with("Read image file [image/png] 8000x6000, "),
                "{}",
                text_of(&output)
            );
            assert!(!text_of(&output).contains("scaled down"));
            assert_eq!(output.details["image"]["scaled"], Value::Null);
            // Why not is kept beside the result.
            assert!(output.details["scaleError"].is_string());
            assert!(output.details["scaleMs"].is_u64());
        }
        // More pixels than the scaler is handed: not asked at all.
        fs::write(bench.cwd.join("vast.png"), samples::png(20_000, 20_000)).unwrap();
        let scaler = Shrink::to(samples::jpeg(2_000, 2_000), (20_000, 20_000));
        let output = read_with(&bench, &scaler, "vast.png").unwrap();
        assert_eq!(scaler.calls(), 0);
        assert!(text_of(&output).starts_with("Read image file [image/png] 20000x20000, "));

        // Over what a provider takes there is nothing to fall back to.
        let mut large = samples::png(4_000, 3_000);
        large.resize(MAX_IMAGE_BYTES + 10, 0);
        fs::write(bench.cwd.join("large.png"), &large).unwrap();
        let scaler = Shrink::failing("the image stays too large");
        assert_eq!(
            read_with(&bench, &scaler, "large.png").unwrap_err(),
            "The image is too large (5.0 MiB; the limit is 5.0 MiB) and could not be made \
             smaller: the image stays too large."
        );
        // With a scaler that works the same file is read.
        let scaler = Shrink::to(samples::jpeg(2_000, 1_500), (4_000, 3_000));
        let output = read_with(&bench, &scaler, "large.png").unwrap();
        assert!(text_of(&output).contains("original 4000x3000, shown 2000x1500"));
        assert!(text_of(&output).contains("by 2.000 to get"));

        // More bytes than a scaler is handed.
        let scaler = Shrink::failing("never asked");
        let mut huge = samples::png(4_000, 3_000);
        huge.resize(MAX_SCALED_INPUT_BYTES as usize + 1, 0);
        fs::write(bench.cwd.join("huge.png"), &huge).unwrap();
        assert_eq!(
            read_with(&bench, &scaler, "huge.png").unwrap_err(),
            "The image is too large to be made smaller (32.0 MiB; the limit is 32.0 MiB)."
        );
        assert_eq!(scaler.calls(), 0);
    }

    #[test]
    fn a_pdf_is_read_as_the_text_of_its_pages_by_lines() {
        use crate::agent_rt::pdf::samples as pdfs;
        let bench = Bench::new();
        let lines = ["나루 브라우저 시험 문서", "둘째 줄 with English"];
        fs::write(
            bench.session.join("attachments").join("보고서.pdf"),
            pdfs::korean(&lines),
        )
        .unwrap();
        let output = read(&bench, json!({"path": "./attachments/보고서.pdf"})).unwrap();
        assert_eq!(
            text_of(&output),
            "--- Page 1 ---\n나루 브라우저 시험 문서\n둘째 줄 with English"
        );
        assert!(!output.is_error);
        assert_eq!(output.details["totalLines"], 3);
        assert_eq!(
            output.details["pdf"],
            json!({"pages": 1, "pagesRead": 1, "pagesFailed": 0, "noText": false, "cut": false})
        );

        // Lines are taken as of a text file, and the calls that go on read
        // what the first one kept.
        fs::write(
            bench.cwd.join("two.PDF"),
            pdfs::latin(&[&["first", "second", "third"], &["fourth"]]),
        )
        .unwrap();
        let whole = read(&bench, json!({"path": "two.PDF"})).unwrap();
        assert_eq!(
            text_of(&whole),
            "--- Page 1 ---\nfirst\nsecond\nthird\n\n--- Page 2 ---\nfourth"
        );
        let part = read(&bench, json!({"path": "two.PDF", "offset": 2, "limit": 2})).unwrap();
        assert_eq!(
            text_of(&part),
            "first\nsecond\n\n[Showing lines 2-3 of 7. Use offset=4 to continue.]"
        );
        assert_eq!(part.details["pdf"], json!({"cached": true}));
        let kept: Vec<String> = fs::read_dir(bench.session.join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("read-file-pdf-") && name.ends_with(".txt"))
            .collect();
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert_eq!(
            read(&bench, json!({"path": "two.PDF", "offset": 9})).unwrap_err(),
            "Offset 9 is beyond the end of the file (7 lines)."
        );

        // A PDF under another name is one by how it begins.
        fs::write(bench.cwd.join("scan.dat"), pdfs::latin(&[&["as data"]])).unwrap();
        assert_eq!(
            text_of(&read(&bench, json!({"path": "scan.dat"})).unwrap()),
            "--- Page 1 ---\nas data"
        );
        // What is named a PDF and is none.
        fs::write(bench.cwd.join("fake.pdf"), b"just text").unwrap();
        assert!(read(&bench, json!({"path": "fake.pdf"}))
            .unwrap_err()
            .starts_with("The PDF could not be read: "));
        // A file that changed is read again.
        fs::write(bench.cwd.join("two.PDF"), pdfs::latin(&[&["changed text"]])).unwrap();
        assert_eq!(
            text_of(&read(&bench, json!({"path": "two.PDF"})).unwrap()),
            "--- Page 1 ---\nchanged text"
        );
    }

    #[test]
    fn security_blocks_protected_secrets_system_dirs_and_reparse_junctions() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("backup.naruvault"), "vault-secret").unwrap();
        fs::write(bench.cwd.join("token.dpapi"), "sealed-secret").unwrap();
        fs::write(bench.cwd.join("Cookies"), "cookie-db").unwrap();
        fs::write(bench.cwd.join("note.txt"), "ok").unwrap();

        for blocked in [
            "backup.naruvault",
            "BACKUP.NARUVAULT.",
            "token.dpapi",
            "Cookies",
            "note.txt:ads",
            "CON",
            "artifacts/../../outside.txt",
        ] {
            assert!(
                read(&bench, json!({"path": blocked})).is_err(),
                "expected {blocked} to be blocked"
            );
        }

        #[cfg(windows)]
        {
            if let Some(sys_root) = std::env::var_os("SystemRoot") {
                let win_ini = Path::new(&sys_root).join("win.ini");
                let err =
                    read(&bench, json!({"path": win_ini.to_string_lossy()})).unwrap_err();
                assert!(err.contains("system directories"), "{err}");
            }

            let outside = bench._root.path().join("outside_read");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("secret.txt"), "secret-data").unwrap();
            let junc = bench.cwd.join("junc_read");
            crate::agent_rt::paths::tests::create_ntfs_junction(&junc, &outside);
            let err = read(&bench, json!({"path": "junc_read/secret.txt"})).unwrap_err();
            assert!(err.contains("Reparse point blocked"), "{err}");
            fs::remove_dir(&junc).unwrap();
        }
    }
}
