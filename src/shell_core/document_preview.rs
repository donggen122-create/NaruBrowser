//! Read-only text from an Office or HWPX artifact in the shown conversation.
//! The verified file is parsed in memory by the same bounded readers used for
//! uploads, on the request worker. This does not stage an attachment.

use super::{read_artifact_preview_bytes, SessionFileError, ShellHandle, MAX_SESSION_FILE_BYTES};
use crate::{agent_rt::tools::prefix_at_boundary, docx_text, hwpx_text, pptx_text, xlsx_text};

const TEXT_BYTES: usize = super::TEXT_PREVIEW_BYTES as usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentPreview {
    pub text: String,
    pub cut: bool,
}

impl DocumentPreview {
    pub fn to_json(&self) -> String {
        serde_json::json!({
            "ok": true,
            "text": self.text,
            "cut": self.cut,
        })
        .to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentPreviewError {
    NotFound,
    TooLarge,
    Busy,
    Empty,
    ContentTooLarge,
    Invalid,
}

impl DocumentPreviewError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::TooLarge => "file_too_large",
            Self::Busy => "document_busy",
            Self::Empty => "document_empty",
            Self::ContentTooLarge => "document_content_too_large",
            Self::Invalid => "document_invalid",
        }
    }
}

type ExtractText = fn(&[u8]) -> Result<String, String>;

fn extractor(name: &str) -> Option<ExtractText> {
    if docx_text::is_docx_name(name) {
        Some(docx_text::extract_text)
    } else if pptx_text::is_pptx_name(name) {
        Some(pptx_text::extract_text)
    } else if xlsx_text::is_xlsx_name(name) {
        Some(xlsx_text::extract_text)
    } else if hwpx_text::is_hwpx_name(name) {
        Some(hwpx_text::extract_text)
    } else {
        None
    }
}

fn preview_error(reason: String) -> DocumentPreviewError {
    match reason.as_str() {
        docx_text::DOCX_EMPTY | pptx_text::PPTX_EMPTY | xlsx_text::XLSX_EMPTY | hwpx_text::HWPX_EMPTY => {
            DocumentPreviewError::Empty
        }
        docx_text::DOCX_CONTENT_TOO_LARGE
        | docx_text::DOCX_TEXT_TOO_LONG
        | pptx_text::PPTX_CONTENT_TOO_LARGE
        | pptx_text::PPTX_TEXT_TOO_LONG
        | pptx_text::PPTX_TOO_MANY_SLIDES
        | xlsx_text::XLSX_CONTENT_TOO_LARGE
        | xlsx_text::XLSX_TEXT_TOO_LONG
        | xlsx_text::XLSX_TOO_MANY_SHEETS
        | hwpx_text::HWPX_CONTENT_TOO_LARGE
        | hwpx_text::HWPX_TEXT_TOO_LONG => DocumentPreviewError::ContentTooLarge,
        _ => DocumentPreviewError::Invalid,
    }
}

impl ShellHandle {
    /// Extracts the body of one supported document artifact on the calling
    /// thread, bounded by the preview and document parsers' existing limits.
    pub fn session_document_preview(
        &self,
        conversation_id: &str,
        path: &str,
    ) -> Result<DocumentPreview, DocumentPreviewError> {
        let name = path
            .strip_prefix("artifacts/")
            .and_then(|below| below.rsplit('/').next())
            .ok_or(DocumentPreviewError::NotFound)?;
        let extract = extractor(name).ok_or(DocumentPreviewError::NotFound)?;
        let dir = self
            .shown_session_dir(conversation_id)
            .ok_or(DocumentPreviewError::NotFound)?;
        let real = crate::session_artifacts::live_file(&dir, path)
            .ok_or(DocumentPreviewError::NotFound)?;
        let _slot = super::pdf_preview::reserve_slot().ok_or(DocumentPreviewError::Busy)?;
        let bytes = read_artifact_preview_bytes(&real, MAX_SESSION_FILE_BYTES).map_err(|error| {
            match error {
                SessionFileError::NotFound => DocumentPreviewError::NotFound,
                SessionFileError::TooLarge => DocumentPreviewError::TooLarge,
            }
        })?;
        let mut text = extract(&bytes).map_err(preview_error)?;
        let cut = text.len() > TEXT_BYTES;
        if cut {
            text.truncate(prefix_at_boundary(&text, TEXT_BYTES).len());
        }
        Ok(DocumentPreview { text, cut })
    }
}
