//! Composer staging, attachment resolution, and folder selection.

use super::*;

pub(super) enum StagedClaudeAttachment {
    Text(StagedClaudeText),
    Image(StagedClaudeImage),
}

pub(super) struct StagedClaudeText {
    pub(super) digest: String,
    pub(super) chars: usize,
}

pub(super) struct StagedClaudeImage {
    #[allow(dead_code)]
    pub(super) width: u32,
    #[allow(dead_code)]
    pub(super) height: u32,
    #[allow(dead_code)]
    pub(super) format: crate::ai::claude_image::AllowedClaudeImageFormat,
    pub(super) provenance: Option<crate::ai::claude_image::ImageProvenance>,
}

/// A folder that is itself there: not a link or a junction to somewhere
/// else.
fn is_plain_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|metadata| {
        let kind = metadata.file_type();
        kind.is_dir() && !kind.is_symlink()
    })
}

/// Empties the folder uploads wait in (docs/CEF_R5_CONTEXT.md, 2.3). What
/// is removed is what is directly in `<data dir>\ai-staging`, and only when
/// that folder is really there: a link in its place is left alone, and so
/// is whatever it leads to.
pub(super) fn empty_staging(data_dir: &Path) {
    let staging = data_dir.join(agent_rt::attachments::STAGING_DIR);
    if !is_plain_dir(&staging) {
        return;
    }
    let real = std::fs::canonicalize(&staging).ok();
    let expected = std::fs::canonicalize(data_dir)
        .ok()
        .map(|dir| dir.join(agent_rt::attachments::STAGING_DIR));
    if real.is_none() || real != expected {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&staging) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // A link is removed as a link; what it points at stays.
        let _ = if is_plain_dir(&path) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path))
        };
    }
}

impl Core {
    /// What `ai_send` attaches, as the runtime takes it
    /// (docs/CEF_R5_CONTEXT.md, 9.1 and 9.2), and the ids of its uploaded
    /// files. A file and a folder are looked up by the id the core gave
    /// them: nothing a screen says names a path. Nothing is moved here.
    pub(super) fn rt_attachments(
        &self,
        items: Vec<SendAttachment>,
        project_chat: Option<&str>,
    ) -> Result<(Vec<agent_rt::AttachmentInput>, Vec<String>), String> {
        use agent_rt::attachments::{SelectionInput, SelectionKind, SourceKind};
        use agent_rt::AttachmentInput;
        if items.len() > agent_rt::attachments::MAX_ATTACHMENTS {
            return Err(RT_TOO_MANY_ATTACHMENTS.into());
        }
        let mut inputs = Vec::with_capacity(items.len());
        let mut files: Vec<String> = Vec::new();
        for item in items {
            match item {
                SendAttachment::File { id } => {
                    let staged = self.staged.get(&id).ok_or(RT_FILE_GONE)?;
                    // A chip is one file, however often its id comes.
                    if files.contains(&id) {
                        continue;
                    }
                    inputs.push(AttachmentInput::File {
                        id: id.clone(),
                        name: staged.name.clone(),
                        mime_type: staged.mime_type.clone(),
                        staged: staged.path.clone(),
                        pasted_text: staged.pasted_text.clone(),
                        claude_text_digest: None,
                        claude_image_provenance: None,
                    });
                    files.push(id);
                }
                SendAttachment::Directory { id } => {
                    let project_path;
                    let path = if let Some(path) = self.picked_folders.get(&id) {
                        path
                    } else {
                        let ticket = project_chat
                            .and_then(|chat| self.project_folder_picks.get(chat))
                            .filter(|t| t.id == id)
                            .ok_or(RT_FOLDER_GONE)?;
                        if self.workspace.active().and_then(|c| c.project_id.as_ref())
                            != Some(&ticket.project)
                            || self.project_archive.archived_at(&ticket.project).is_some()
                        {
                            return Err(RT_FOLDER_GONE.into());
                        }
                        project_path = self
                            .project_folders
                            .selected(&ticket.project, &ticket.revision)?;
                        &project_path
                    };
                    if !path.is_dir() {
                        return Err(RT_FOLDER_GONE.into());
                    }
                    inputs.push(AttachmentInput::Directory {
                        id,
                        name: path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        path: path.clone(),
                    });
                }
                SendAttachment::Tab {
                    target_id,
                    name,
                    url,
                    current,
                } => {
                    let target_id = target_id.trim().to_owned();
                    let known = !target_id.is_empty()
                        && target_id.len() <= 128
                        && url.len() <= 8_192
                        && crate::agent_url_policy::allowed_agent_url(&url);
                    if !known {
                        return Err(RT_TAB_FORBIDDEN.into());
                    }
                    inputs.push(AttachmentInput::Tab {
                        name: clean_title(&name),
                        url,
                        target_id,
                        current,
                    });
                }
                SendAttachment::Selection {
                    selection_kind,
                    source_kind,
                    text,
                    truncated,
                    comment,
                    element_summary,
                    preview_image,
                    elements,
                } => {
                    let region = selection_kind == SelectionKind::Region;
                    // A selection of nothing says nothing.
                    if !region && text.trim().is_empty() {
                        continue;
                    }
                    inputs.push(AttachmentInput::Selection(SelectionInput {
                        selection_kind,
                        source_kind: source_kind.unwrap_or(if region {
                            SourceKind::Region
                        } else {
                            SourceKind::Document
                        }),
                        text,
                        truncated,
                        comment: comment.filter(|comment| !comment.trim().is_empty()),
                        element_summary,
                        preview_image,
                        elements,
                    }));
                }
            }
        }
        Ok((inputs, files))
    }

    /// Keeps an uploaded file until its message is sent
    /// (docs/CEF_R5_CONTEXT.md, 2.3): in a folder of its own below
    /// `ai-staging` of the data directory, which is outside of the account
    /// root and which no file tool of the agent reads or writes. Answers
    /// with what a screen shows of it.
    #[cfg(test)]
    pub(super) fn stage_file(
        &mut self,
        name: &str,
        content_type: &str,
        pasted: bool,
        bytes: Vec<u8>,
    ) -> Result<serde_json::Value, String> {
        self.stage_file_with_provenance(
            name,
            content_type,
            pasted,
            Some(crate::ai::claude_image::ImageProvenance::default()),
            bytes,
        )
    }

    pub(super) fn stage_file_with_provenance(
        &mut self,
        name: &str,
        content_type: &str,
        pasted: bool,
        provenance: Option<crate::ai::claude_image::ImageProvenance>,
        bytes: Vec<u8>,
    ) -> Result<serde_json::Value, String> {
        let name = file_attach::decode_name(name)?;
        self.stage_named(name, content_type, pasted, provenance, bytes, None)
    }

    /// Keeps the text extracted from an Office document as a plain UTF-8 text
    /// file named `<source name>.txt`, as any text upload is kept: the model
    /// reads it with `read_file` like the others. The answer says where the
    /// text came from (`extracted_text`), so a chip can say it is extracted
    /// text. `name` is the original percent-encoded upload name.
    pub(super) fn stage_document_text(
        &mut self,
        name: &str,
        text: Vec<u8>,
        source_kind: &str,
    ) -> Result<serde_json::Value, String> {
        let original = file_attach::decode_name(name)?;
        let source = {
            let text =
                std::str::from_utf8(&text).map_err(|_| "추출한 문서 본문을 읽을 수 없습니다.")?;
            serde_json::json!({
                "source_kind": source_kind, "source_name": original,
                // As a screen counts the characters of a text.
                "character_count": text.encode_utf16().count() as u64,
                "preview": crate::office_package::preview(text, crate::docx_text::PREVIEW_CHARS),
            })
        };
        self.stage_named(
            format!("{original}.txt"),
            "text/plain",
            false,
            None,
            text,
            Some(source),
        )
    }

    /// What [`Self::stage_file_with_provenance`] and [`Self::stage_document_text`] share: the
    /// checks of the bytes, then the folder of the upload. Nothing is
    /// written, and nothing staged before is touched, when a check fails.
    fn stage_named(
        &mut self,
        name: String,
        content_type: &str,
        pasted: bool,
        provenance: Option<crate::ai::claude_image::ImageProvenance>,
        bytes: Vec<u8>,
        extracted: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        use agent_rt::attachments::{stored_name, PastedText, PASTED_PREVIEW_CHARS, STAGING_DIR};
        let staged = file_attach::classify_staged(&name, content_type, &bytes)?;
        if extracted.is_some() && staged.kind != file_attach::StagedKind::Text {
            return Err("추출한 문서 본문을 텍스트로 첨부할 수 없습니다.".into());
        }
        let pasted_text = match (pasted, std::str::from_utf8(&bytes)) {
            (false, _) => None,
            (true, Ok(text)) if staged.kind == file_attach::StagedKind::Text => {
                let text = text.strip_prefix('\u{feff}').unwrap_or(text);
                let preview: String = text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(PASTED_PREVIEW_CHARS)
                    .collect();
                Some(PastedText {
                    // As a screen counts the characters of a text.
                    character_count: text.encode_utf16().count() as u64,
                    preview,
                })
            }
            // What was pasted as text is text.
            (true, _) => return Err(file_attach::STAGED_UNSUPPORTED.into()),
        };
        // Capture eligibility and the digest from the upload, while the
        // chosen bytes are still in memory. Generated text is a different
        // attachment type, even though it also stages as text/plain.
        let claude_attachment = if !pasted && extracted.is_none() {
            match staged.kind {
                file_attach::StagedKind::Text => {
                    file_attach::claude_text_file(&name, content_type, &bytes).map(|file| {
                        StagedClaudeAttachment::Text(StagedClaudeText {
                            digest: agent_rt::attachments::claude_text_digest(&bytes),
                            chars: file.text.chars().count(),
                        })
                    })
                }
                file_attach::StagedKind::Image { format, .. } => {
                    if provenance
                        .as_ref()
                        .is_none_or(crate::ai::claude_image::ImageProvenance::is_blocked)
                    {
                        Err(
                            crate::ai::claude_image::ClaudeImageError::SensitiveSourceBlocked
                                .user_message()
                                .into(),
                        )
                    } else {
                        file_attach::validate_claude_image_upload(&bytes, format).map(
                            |(cl_fmt, width, height)| {
                                StagedClaudeAttachment::Image(StagedClaudeImage {
                                    width,
                                    height,
                                    format: cl_fmt,
                                    provenance,
                                })
                            },
                        )
                    }
                }
                file_attach::StagedKind::Pdf => Err(file_attach::CLAUDE_TEXT_ONLY.into()),
            }
        } else {
            Err(file_attach::CLAUDE_TEXT_ONLY.into())
        };
        if self.state.provider == Provider::ClaudeCode {
            claude_attachment.as_ref().map_err(Clone::clone)?;
        }
        let id = loop {
            let id: String = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
            if !self.staged.contains_key(&id) {
                break id;
            }
        };
        let dir = self.data_dir.join(STAGING_DIR).join(&id);
        let path = dir.join(stored_name(&name, &staged.mime_type));
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &bytes));
        if written.is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(STAGING_FAILED.into());
        }
        let mut attachment = serde_json::json!({
            "id": id, "name": name, "mime_type": staged.mime_type,
            "size": bytes.len(), "kind": staged.kind_name(),
        });
        if let file_attach::StagedKind::Image { width, height, .. } = staged.kind {
            attachment["width"] = width.into();
            attachment["height"] = height.into();
        }
        if let Some(pasted) = &pasted_text {
            attachment["pasted_text"] = serde_json::json!({
                "character_count": pasted.character_count, "preview": pasted.preview,
            });
        }
        if let Some(extracted) = extracted {
            attachment["extracted_text"] = extracted;
        }
        self.staged.insert(
            id,
            StagedFile {
                name,
                mime_type: staged.mime_type,
                path,
                pasted_text,
                claude_attachment,
            },
        );
        Ok(attachment)
    }

    /// Forgets an uploaded file and removes the folder it was kept in.
    /// After its message was sent the folder is empty: the file itself is
    /// in the session folder then.
    pub(super) fn discard_staged(&mut self, id: &str) {
        let Some(staged) = self.staged.remove(id) else {
            return;
        };
        // Only the folder this core made for the upload: `<staging>\<id>`.
        let staging = self.data_dir.join(agent_rt::attachments::STAGING_DIR);
        let dir = staging.join(id);
        if staged.path.parent() == Some(dir.as_path()) && is_plain_dir(&dir) {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// `ai_context_tabs` and `ai_context_selection`: the browser is asked
    /// on a thread of its own and the command is answered when it has
    /// reported, so neither the owner thread nor another command waits.
    /// What cannot be listed or read is an empty answer, not an error: a
    /// composer asks by itself, whenever the user comes back to it.
    pub(super) fn rt_query(&mut self, query: ContextQuery) -> Result<(), String> {
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        if let ContextQuery::Selection(target_id) | ContextQuery::Region(target_id) = &query {
            if target_id.trim().is_empty() || target_id.len() > 128 {
                return Err(RT_TAB_FORBIDDEN.into());
            }
        }
        let Some(reply) = self.reply.take() else {
            return Ok(());
        };
        let browser = Arc::clone(&rt.browser);
        let sender = rt
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        // The reply is handed to the thread through a slot, so it is still
        // here when the thread cannot be started.
        let slot = Arc::new(Mutex::new(Some(reply)));
        let taken = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("naru-context-query".into())
            .spawn(move || {
                let fields = match query {
                    ContextQuery::Tabs => {
                        let tabs: Vec<serde_json::Value> = browser
                            .open_tabs()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|tab| {
                                serde_json::json!({
                                    "target_id": tab.target_id, "title": clean_title(&tab.title),
                                    "url": tab.url, "active": tab.active,
                                })
                            })
                            .collect();
                        serde_json::json!({ "tabs": tabs })
                    }
                    ContextQuery::Region(target_id) => {
                        let region = browser.pick_region(target_id.trim()).ok().flatten();
                        serde_json::json!({"region": region})
                    }
                    ContextQuery::Selection(target_id) => {
                        let selection =
                            browser.read_selection(target_id.trim()).ok().flatten().map(
                                |selection| {
                                    serde_json::json!({
                                        "text": selection.text,
                                        "source_kind": selection.source_kind.as_str(),
                                        "chars": selection.chars,
                                        "truncated": selection.truncated,
                                    })
                                },
                            );
                        serde_json::json!({ "selection": selection })
                    }
                };
                let reply = taken
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                let Some(reply) = reply else {
                    return;
                };
                let answer = Message::ContextAnswer { reply, fields };
                if let Err(mpsc::SendError(Message::ContextAnswer { reply, .. })) =
                    sender.send(answer)
                {
                    reply(Err(CommandError::Closed));
                }
            });
        if spawned.is_err() {
            self.reply = slot
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            return Err(TABS_UNKNOWN.into());
        }
        Ok(())
    }

    /// `ai_pick_folder`: the folder window of Windows is shown on a thread
    /// of its own, and the command is answered when the user has closed it
    /// (docs/CEF_R5_CONTEXT.md, 9.1). Until then the owner thread goes on
    /// with every other command and with the state. One window at a time:
    /// a second request is refused while the first one waits. Why a pick
    /// was refused or failed is said in its answer only: the screen shows
    /// it where the folder was asked for, and `ai.error` stays as it is.
    pub(super) fn pick_folder(&mut self) -> Result<(), String> {
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        let Some(reply) = self.reply.take() else {
            return Ok(());
        };
        if self.closing {
            self.finished.push((reply, Err(SHUTTING_DOWN.into())));
            return Ok(());
        }
        if self.pick_reply.is_some() || self.app_pick.is_some() {
            self.finished.push((reply, Err(PICKER_OPEN.into())));
            return Ok(());
        }
        let picker = Arc::clone(&rt.picker);
        let sender = rt
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        // The thread holds the way back and nothing else: when the core is
        // gone its report goes nowhere.
        let spawned = std::thread::Builder::new()
            .name("naru-folder-picker".into())
            .spawn(move || {
                let picked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| picker()))
                    .unwrap_or_else(|_| Err(folder_picker::PICKER_FAILED.into()));
                let _ = sender.send(Message::FolderPicked(picked));
            });
        match spawned {
            Ok(_) => self.pick_reply = Some(reply),
            Err(_) => self
                .finished
                .push((reply, Err(folder_picker::PICKER_FAILED.into()))),
        }
        Ok(())
    }

    fn folder_ticket(&mut self, path: PathBuf) -> Result<serde_json::Value, String> {
        if !path.is_absolute() || !path.is_dir() {
            return Err(folder_picker::PICKED_NOT_A_FOLDER.to_owned());
        }
        let id = loop {
            let id: String = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
            if !self.picked_folders.contains_key(&id) {
                break id;
            }
        };
        let folder = Self::folder_reply(&id, &path);
        self.picked_folders.insert(id, path);
        Ok(folder)
    }

    pub(super) fn folder_reply(id: &str, path: &Path) -> serde_json::Value {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        serde_json::json!({"id": id, "name": name, "path": path.to_string_lossy()})
    }

    /// The folder window closed. A folder the user chose gets an id, by
    /// which a message attaches it: no screen names a path to `ai_send`.
    pub(super) fn folder_picked(&mut self, picked: folder_picker::Picked) {
        let Some(reply) = self.pick_reply.take() else {
            return;
        };
        let folder = picked.and_then(|folder| {
            let Some(path) = folder else {
                return Ok(serde_json::Value::Null);
            };
            self.folder_ticket(path)
        });
        match folder {
            Ok(folder) => {
                let fields = serde_json::json!({ "folder": folder });
                self.finished.push((with_fields(reply, fields), Ok(())));
            }
            Err(error) => self.finished.push((reply, Err(error))),
        }
    }
}
