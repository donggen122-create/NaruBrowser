//! Printable pages and silent recordings from a tracked browser tab.
use super::*;
use crate::agent_rt::browser::session_files;

const MAX_EXPORT: usize = 16 * 1024 * 1024;

impl Run<'_> {
    fn export_path(&self, raw: &str) -> Result<PathBuf, OpError> {
        let path = session_files::resolve(self.env.session_dir, raw, true).map_err(bad)?;
        self.permitted(
            &PermissionRequest::File {
                op: FileOp::Write,
                path: &path,
            },
            Path::new(raw),
        )?;
        Ok(path)
    }

    fn publish_export(&mut self, raw: &str, path: &Path, bytes: &[u8]) -> Result<(), OpError> {
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        session_files::write_limited(self.env.session_dir, raw, path, bytes, MAX_EXPORT)
            .map_err(bad)?;
        if let Some(name) = paths::session_relative(path, self.env.session_dir) {
            if name
                .split_once('/')
                .is_some_and(|(dir, _)| dir.eq_ignore_ascii_case("artifacts"))
                && !self.artifacts.contains(&name)
            {
                self.artifacts.push(name);
            }
        }
        Ok(())
    }

    fn export_document(&self, target: &str) -> Result<(String, Option<String>, String), OpError> {
        let doc = self.top_document(target)?;
        Self::workable(target, &doc.2)?;
        self.permit(OpClass::Read, &doc.2)?;
        if self.top_document(target)? != doc {
            return Err(bad("The tab navigated before capture."));
        }
        Ok(doc)
    }

    pub(super) fn page_pdf(&mut self, a: &Value) -> Handled {
        let target = self.target(a)?;
        self.tab_ready(target)?;
        let document = self.export_document(target)?;
        let raw = optional_text(a, "path")?;
        let destination = raw.map(|path| self.export_path(path)).transpose()?;
        let mut params = json!({"printBackground":true});
        for key in [
            "paperWidth",
            "paperHeight",
            "marginTop",
            "marginRight",
            "marginBottom",
            "marginLeft",
            "scale",
        ] {
            if a.get(key).is_some() {
                let (min, max) = match key {
                    "paperWidth" | "paperHeight" => (0.01, 200.0),
                    "scale" => (0.1, 2.0),
                    _ => (0.0, 200.0),
                };
                params[key] = json!(number(a, key, min, max)?);
            }
        }
        for key in ["landscape", "preferCSSPageSize", "printBackground"] {
            if let Some(val) = a.get(key) {
                params[key] = json!(val.as_bool().ok_or_else(|| bad("Invalid PDF option."))?);
            }
        }
        if let Some(ranges) = optional_text(a, "pageRanges")? {
            if ranges.len() > 256
                || !ranges
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b", -".contains(&b))
            {
                return Err(bad("Invalid page ranges."));
            }
            params["pageRanges"] = json!(ranges);
        }
        if self.top_document(target)? != document {
            return Err(bad("The tab navigated before printing."));
        }
        use std::io::Read;
        let output =
            super::super::engine::PdfOutput::create().map_err(|_| bad("Cannot stage the PDF."))?;
        self.host.ask(
            "print_pdf",
            self.budget(Duration::from_secs(45)),
            Some(self.env.cancel),
            |id| self.engine.print_pdf(id, target, params, output.clone()),
        )?;
        let file = fs::File::open(output.path()).map_err(|_| bad("Cannot read the PDF."))?;
        let mut bytes = Vec::new();
        file.take(MAX_EXPORT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| bad("Cannot read the PDF."))?;
        if bytes.len() > MAX_EXPORT {
            return Err(bad("PDF exceeds 16 MiB."));
        }
        if !bytes.starts_with(b"%PDF-") {
            return Err(bad("Chromium returned an invalid PDF."));
        }
        if self.top_document(target)? != document {
            return Err(bad("The tab navigated during printing."));
        }
        if let (Some(raw), Some(path)) = (raw, destination) {
            self.publish_export(raw, &path, &bytes)?;
        }
        value(json!(
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }

    fn recording_target<'a>(&self, a: &'a Value) -> Result<&'a str, OpError> {
        let target = self.target(a)?;
        if !self
            .session
            .lock()
            .tab(target)
            .is_some_and(|tab| tab.record.ownership == TabOwnership::Owned)
        {
            return Err(bad("Record a tab opened by this session."));
        }
        Ok(target)
    }

    pub(super) fn video_frame(&self, a: &Value) -> Handled {
        let target = self.recording_target(a)?;
        self.tab_ready(target)?;
        let doc = self.export_document(target)?;
        let token = json!([doc.0, doc.1, doc.2]);
        if !a["document"].is_null() && a["document"] != token {
            return Err(bad("The recorded tab navigated."));
        }
        let quality = a["quality"]
            .as_u64()
            .filter(|q| (1..=100).contains(q))
            .unwrap_or(65);
        let shot = self.cdp(
            target,
            None,
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":quality,"captureBeyondViewport":false}),
        )?;
        let data = shot["data"]
            .as_str()
            .filter(|data| data.len() <= 4 * 1024 * 1024)
            .ok_or_else(|| bad("Recording frame is too large."))?;
        if self.top_document(target)? != doc {
            return Err(bad("The recorded tab navigated."));
        }
        value(json!({"document":token,"data":data}))
    }

    pub(super) fn video_save(&mut self, a: &Value) -> Handled {
        let target = self.recording_target(a)?;
        let doc = self.export_document(target)?;
        if a["document"] != json!([doc.0, doc.1, doc.2]) {
            return Err(bad("The recorded tab navigated."));
        }
        let raw = text(a, "path")?;
        let data = a["data"]
            .as_str()
            .filter(|s| s.len() <= 4 * MAX_EXPORT.div_ceil(3))
            .ok_or_else(|| bad("Recording exceeds 16 MiB."))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| bad("Invalid recording."))?;
        if bytes.len() < 12
            || bytes.len() > MAX_EXPORT
            || &bytes[..4] != b"RIFF"
            || &bytes[8..12] != b"AVI "
        {
            return Err(bad("Invalid AVI recording."));
        }
        let path = self.export_path(raw)?;
        if self.top_document(target)? != doc {
            return Err(bad("The recorded tab navigated."));
        }
        self.publish_export(raw, &path, &bytes)?;
        value(json!(raw))
    }
}
