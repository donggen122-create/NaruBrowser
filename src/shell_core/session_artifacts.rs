//! Owner-thread checks and operations for session artifacts.

use super::*;

fn artifact_add_error(refused: crate::session_artifacts::AddRefused, too_large: &str) -> String {
    use crate::session_artifacts::AddRefused;
    match refused {
        AddRefused::Folder => RT_FILE_ADD_NO_FOLDER,
        AddRefused::Name => RT_FILE_RENAME_BAD_NAME,
        AddRefused::TooLong => RT_FILE_ADD_TOO_LONG,
        AddRefused::TooLarge => too_large,
        AddRefused::Data => RT_FILE_ADD_UNREADABLE,
        AddRefused::Exists => RT_FILE_ADD_EXISTS,
        AddRefused::Failed => RT_FILE_ADD_FAILED,
    }
    .to_owned()
}

impl Core {
    /// `ai_session_reveal`: a file of the session selected in its folder in
    /// the file explorer. The file must pass the judgement of the file route for this
    /// conversation and exist; anything else is refused and nothing opens.
    pub(super) fn rt_reveal(&self, conversation_id: &str, path: &str) -> Result<(), String> {
        self.rt_session(conversation_id)?;
        let opener = Arc::clone(&self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.opener);
        let account_root = self.data_dir.join("ai");
        let dir = agent_rt::session::find_dir(&account_root, conversation_id)
            .ok()
            .flatten()
            .ok_or(RT_REVEAL_NO_FILE)?;
        let file = agent_rt::resolve_session_file(&dir, path).map_err(|_| RT_REVEAL_NO_FILE)?;
        opener(&file).map_err(|_| RT_REVEAL_FAILED.to_owned())
    }

    /// `ai_session_copy_file`: one plain file of `artifacts/` of the
    /// conversation open on the screen as a file object on the clipboard.
    /// The path and the payload are checked in full before the clipboard is
    /// touched, so a refusal leaves what the user had on it.
    pub(super) fn rt_copy_file(&self, conversation_id: &str, path: &str) -> Result<(), String> {
        let sink = Arc::clone(&self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.file_clipboard);
        let dir = self.open_artifact_session(conversation_id, RT_COPY_FILE_NO_FILE)?;
        let payload = crate::session_artifacts::live_file(&dir, path)
            .and_then(|file| file_clipboard::payload(&file))
            .ok_or(RT_COPY_FILE_NO_FILE)?;
        sink(&payload).map_err(|_| RT_COPY_FILE_FAILED.to_owned())
    }

    pub(super) fn rt_open_with(&mut self, conversation_id: &str, path: String) {
        let Some(reply) = self.reply.take() else {
            return;
        };
        match self.start_app_picker(conversation_id, path) {
            Ok(stop) => self.app_pick = Some((reply, stop)),
            Err(error) => self.finished.push((reply, Err(error))),
        }
    }

    fn start_app_picker(
        &self,
        conversation_id: &str,
        path: String,
    ) -> Result<Arc<AtomicBool>, String> {
        if self.closing {
            return Err(SHUTTING_DOWN.into());
        }
        if self.app_pick.is_some() || self.pick_reply.is_some() {
            return Err(RT_OPEN_WITH_BUSY.into());
        }
        let dir = self.open_artifact_session(conversation_id, RT_REVEAL_NO_FILE)?;
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        let picker = Arc::clone(&rt.app_picker);
        let sender = rt
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("naru-app-picker".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::session_artifacts::with_live_file(&dir, &path, |file| {
                        if !app_picker::supported(file) {
                            return Err(RT_OPEN_WITH_UNSUPPORTED);
                        }
                        if stopping.load(Ordering::Acquire) {
                            return Err(SHUTTING_DOWN);
                        }
                        match picker(file) {
                            Ok(app_picker::Picked::Opened | app_picker::Picked::Cancelled) => {
                                Ok(())
                            }
                            Err(()) => Err(RT_OPEN_WITH_FAILED),
                        }
                    })
                    .unwrap_or(Err(RT_REVEAL_NO_FILE))
                }))
                .unwrap_or(Err(RT_OPEN_WITH_FAILED));
                let _ = sender.send(Message::AppPicked(result));
            })
            .map_err(|_| RT_OPEN_WITH_FAILED.to_owned())?;
        Ok(stop)
    }

    fn open_artifact_session(&self, id: &str, unavailable: &str) -> Result<PathBuf, String> {
        self.rt_session(id)?;
        if self.workspace.active_id.as_deref() != Some(id) {
            return Err(unavailable.to_owned());
        }
        agent_rt::session::find_dir(&self.data_dir.join("ai"), id)
            .ok()
            .flatten()
            .ok_or_else(|| unavailable.to_owned())
    }

    /// `ai_session_artifacts`: one folder of `artifacts/` of a conversation
    /// of the new runtime, as names, kinds and sizes. Nothing is changed and
    /// nothing goes to the model.
    pub(super) fn rt_artifacts(
        &self,
        conversation_id: &str,
        path: &str,
        after_kind: Option<&str>,
        after_name: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let dir = self.open_artifact_session(conversation_id, RT_FILES_UNREADABLE)?;
        let after = match (after_kind, after_name) {
            (None, None) => None,
            (Some(kind), Some(name)) => Some(
                crate::session_artifacts::After::parse(kind, name)
                    .ok_or_else(|| RT_FILES_UNREADABLE.to_owned())?,
            ),
            _ => return Err(RT_FILES_UNREADABLE.to_owned()),
        };
        match after.as_ref() {
            Some(cursor) => crate::session_artifacts::list_after(&dir, path, Some(cursor)),
            None => crate::session_artifacts::list(&dir, path),
        }
        .map_err(|_| RT_FILES_UNREADABLE.to_owned())
    }

    /// `ai_session_artifact_rename`: renames an entry in the conversation
    /// open on the screen.
    pub(super) fn rt_artifact_rename(
        &self,
        conversation_id: &str,
        path: &str,
        name: &str,
        kind: crate::session_artifacts::EntryKind,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::{EntryKind, RenameRefused};
        let (missing, bad_name, failed) = match kind {
            EntryKind::File => (
                RT_FILE_RENAME_NO_FILE,
                RT_FILE_RENAME_BAD_NAME,
                RT_FILE_RENAME_FAILED,
            ),
            EntryKind::Folder => (
                RT_FOLDER_RENAME_NO_FOLDER,
                RT_FOLDER_RENAME_BAD_NAME,
                RT_FOLDER_RENAME_FAILED,
            ),
        };
        let dir = self.open_artifact_session(conversation_id, missing)?;
        crate::session_artifacts::rename(&dir, path, name, kind).map_err(|refused| {
            match refused {
                RenameRefused::Entry => missing,
                RenameRefused::Name => bad_name,
                RenameRefused::TooLong => RT_FOLDER_NEW_TOO_LONG,
                RenameRefused::Unchanged => RT_FILE_RENAME_UNCHANGED,
                RenameRefused::Exists => RT_FILE_RENAME_EXISTS,
                RenameRefused::Failed => failed,
            }
            .to_owned()
        })
    }

    pub(super) fn rt_artifact_move(
        &self,
        conversation_id: &str,
        path: &str,
        destination: &str,
        kind: crate::session_artifacts::EntryKind,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::MoveRefused;
        let dir = self.open_artifact_session(conversation_id, RT_ARTIFACT_MOVE_NO_ENTRY)?;
        crate::session_artifacts::move_entry(&dir, path, destination, kind).map_err(|refused| {
            match refused {
                MoveRefused::Entry => RT_ARTIFACT_MOVE_NO_ENTRY,
                MoveRefused::Destination => RT_ARTIFACT_MOVE_NO_DESTINATION,
                MoveRefused::SameFolder => RT_ARTIFACT_MOVE_SAME_FOLDER,
                MoveRefused::InsideSource => RT_ARTIFACT_MOVE_INTO_SELF,
                MoveRefused::TooLong => RT_ARTIFACT_MOVE_TOO_LONG,
                MoveRefused::Exists => RT_ARTIFACT_MOVE_EXISTS,
                MoveRefused::Failed => RT_ARTIFACT_MOVE_FAILED,
            }
            .to_owned()
        })
    }

    /// `ai_session_artifact_add`: a file the user chose goes into the folder
    /// of the panel, for the conversation that is open on the screen.
    pub(super) fn rt_artifact_add(
        &self,
        conversation_id: &str,
        path: &str,
        name: &str,
        data_base64: &str,
    ) -> Result<serde_json::Value, String> {
        let dir = self.open_artifact_session(conversation_id, RT_FILE_ADD_NO_FOLDER)?;
        crate::session_artifacts::add(&dir, path, name, data_base64)
            .map_err(|refused| artifact_add_error(refused, RT_FILE_ADD_TOO_LARGE))
    }

    /// Validates the target and commits the upload in the same owner thread message.
    pub(super) fn rt_artifact_add_bytes(
        &self,
        conversation_id: &str,
        path: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<serde_json::Value, String> {
        self.require_workspace()?;
        if self.workspace.active_id.as_deref() != Some(conversation_id) {
            return Err(RT_FILE_ADD_NO_FOLDER.into());
        }
        let conversation = self.workspace.conversation(conversation_id)?;
        if !conversation.is_v1() {
            return Err(RT_NOT_V1.into());
        }
        if conversation.archived
            || !conversation.is_ordinary()
            || conversation
                .project_id
                .as_deref()
                .is_some_and(|id| self.project_archive.archived_at(id).is_some())
        {
            return Err(RT_FILE_UPLOAD_ORDINARY_ONLY.into());
        }
        if self.unmoved.contains(conversation_id) {
            return Err(MIGRATION_READ_ONLY.into());
        }
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        let record = runtime
            .session_record(conversation_id, conversation.session_dir.as_deref())
            .ok_or(RT_FILE_ADD_NO_FOLDER)?;
        if record.parent_id.is_some()
            || record.routine_id.is_some()
            || record.side_chat_parent_id.is_some()
        {
            return Err(RT_FILE_UPLOAD_ORDINARY_ONLY.into());
        }
        if record.permission_mode == PermissionMode::ReadOnly {
            return Err(RT_FILE_UPLOAD_READ_ONLY.into());
        }
        // Follow the workspace's exact folder when it records one. Older
        // entries without a folder use the same id lookup as the file panel.
        let account_root = self.data_dir.join("ai");
        let dir = match conversation.session_dir.as_deref() {
            Some(folder) if agent_rt::session::id_of_folder(folder) == Some(conversation_id) => {
                agent_rt::session::sessions_root(&account_root).join(folder)
            }
            Some(_) => return Err(RT_FILE_ADD_NO_FOLDER.into()),
            None => agent_rt::session::find_dir(&account_root, conversation_id)
                .ok()
                .flatten()
                .ok_or(RT_FILE_ADD_NO_FOLDER)?,
        };
        crate::session_artifacts::add_bytes(&dir, path, name, bytes)
            .map_err(|refused| artifact_add_error(refused, RT_FILE_UPLOAD_TOO_LARGE))
    }

    /// `ai_session_artifact_create_folder`: one new empty folder in the folder
    /// of the panel, for the conversation that is open on the screen.
    pub(super) fn rt_artifact_create_folder(
        &self,
        conversation_id: &str,
        path: &str,
        name: &str,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::FolderRefused;
        let dir = self.open_artifact_session(conversation_id, RT_FOLDER_NEW_NO_FOLDER)?;
        crate::session_artifacts::create_folder(&dir, path, name).map_err(|refused| {
            match refused {
                FolderRefused::Folder => RT_FOLDER_NEW_NO_FOLDER,
                FolderRefused::Name => RT_FILE_RENAME_BAD_NAME,
                FolderRefused::TooLong => RT_FOLDER_NEW_TOO_LONG,
                FolderRefused::Exists => RT_FOLDER_NEW_EXISTS,
                FolderRefused::Failed => RT_FOLDER_NEW_FAILED,
            }
            .to_owned()
        })
    }

    /// `ai_session_artifact_trash`: the file of the panel goes into the
    /// private trash of the conversation that is open on the screen.
    pub(super) fn rt_artifact_trash(
        &self,
        conversation_id: &str,
        path: &str,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::trash::{self, TrashRefused};
        let dir = self.open_artifact_session(conversation_id, RT_FILE_TRASH_NO_FILE)?;
        trash::put(&dir, path).map_err(|refused| {
            match refused {
                TrashRefused::File => RT_FILE_TRASH_NO_FILE,
                TrashRefused::Failed => RT_FILE_TRASH_FAILED,
            }
            .to_owned()
        })
    }

    pub(super) fn rt_artifact_trash_list(
        &self,
        conversation_id: &str,
        after_trashed_at: Option<u64>,
        after_id: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::trash::{self, TrashAfter};
        let after = match (after_trashed_at, after_id) {
            (None, None) => None,
            (Some(at), Some(id)) => {
                Some(TrashAfter::parse(at, id).ok_or_else(|| RT_TRASH_UNREADABLE.to_owned())?)
            }
            _ => return Err(RT_TRASH_UNREADABLE.to_owned()),
        };
        let dir = self.open_artifact_session(conversation_id, RT_TRASH_UNREADABLE)?;
        match after.as_ref() {
            Some(cursor) => trash::list_after(&dir, Some(cursor)),
            None => trash::list(&dir),
        }
        .map_err(|_| RT_TRASH_UNREADABLE.to_owned())
    }

    /// `ai_session_artifact_restore`: an item of the trash of the open
    /// conversation goes back to its old path, never over another file.
    pub(super) fn rt_artifact_restore(
        &self,
        conversation_id: &str,
        id: &str,
        new_name: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::trash::{self, RestoreRefused};
        let dir = self.open_artifact_session(conversation_id, RT_RESTORE_NO_ITEM)?;
        trash::restore_as(&dir, id, new_name).map_err(|refused| {
            match refused {
                RestoreRefused::Name => RT_RESTORE_BAD_NAME,
                RestoreRefused::Item => RT_RESTORE_NO_ITEM,
                RestoreRefused::Folder => RT_RESTORE_NO_FOLDER,
                RestoreRefused::Exists => RT_RESTORE_EXISTS,
                RestoreRefused::Failed => RT_RESTORE_FAILED,
            }
            .to_owned()
        })
    }

    pub(super) fn rt_artifact_purge(
        &self,
        conversation_id: &str,
        id: &str,
    ) -> Result<serde_json::Value, String> {
        use crate::session_artifacts::trash::{self, PurgeRefused};
        let dir = self.open_artifact_session(conversation_id, RT_PURGE_NO_ITEM)?;
        trash::purge(&dir, id).map_err(|refused| {
            match refused {
                PurgeRefused::Item => RT_PURGE_NO_ITEM,
                PurgeRefused::Failed => RT_PURGE_FAILED,
            }
            .to_owned()
        })
    }
}
