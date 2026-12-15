//! `write_file`: a new file, never over an existing one
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4).

use super::diff::diff_new;
use super::{format_size, FileAccess, Tool, ToolContext, ToolOutput};
use crate::agent_rt::paths::{
    self, session_relative, FsSecurityError, OpenVerifiedError, ResolvedPath,
};
use crate::agent_rt::permission::{
    blocked_executable_extension, has_ntfs_ads, is_protected_name, is_session_state_name,
    is_system_directory, FileOp,
};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Maximum payload size `write_file` accepts (16 MiB).
pub const MAX_WRITE_BYTES: u64 = 16 * 1024 * 1024;

const DESCRIPTION: &str = "Create a new file with the given content. The file must not exist \
    yet: this tool never overwrites, so change an existing file with edit_file. Missing parent \
    folders are created. Relative paths starting with artifacts/ or tmp/ belong to the session \
    folder (artifacts/ is what the user sees); other relative paths are taken from the working \
    directory.";

pub struct WriteFile;

/// How a changed file is named in `details`: relative to the session folder
/// when it is inside it, otherwise the absolute path.
pub(super) fn shown_name(resolved: &ResolvedPath, session_dir: &Path) -> (String, Option<String>) {
    match session_relative(&resolved.real, session_dir) {
        Some(relative) => (relative.clone(), Some(relative)),
        None => (resolved.display.to_string_lossy().into_owned(), None),
    }
}

pub(super) fn enforce_write_security(
    resolved: &ResolvedPath,
    session_dir: &Path,
) -> Result<(), FsSecurityError> {
    for candidate in [&resolved.display, &resolved.real] {
        if has_ntfs_ads(candidate) {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "NTFS alternate data streams are not allowed.",
            });
        }
        if let Some(ext) = blocked_executable_extension(candidate) {
            return Err(FsSecurityError::ExecutableExtensionBlocked { ext });
        }
        if is_system_directory(candidate) {
            return Err(FsSecurityError::SystemDirectoryBlocked);
        }
        if candidate
            .file_name()
            .is_some_and(|name| is_protected_name(&name.to_string_lossy()))
        {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "Protected credential or vault files cannot be written.",
            });
        }
    }
    // Block direct writes to session state files (`session.json*`, `session_seq*`,
    // `pending_executions.json*`, `messages.jsonl`).
    if let Some(rel) = session_relative(&resolved.real, session_dir) {
        if !rel.contains('/') && is_session_state_name(&rel) {
            return Err(FsSecurityError::ProtectedPathBlocked {
                reason: "Session state files cannot be modified.",
            });
        }
    }
    Ok(())
}

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string", "minLength": 1,
                    "description": "The file to create."
                },
                "content": {
                    "type": "string",
                    "description": "The whole content of the file."
                }
            },
            "required": ["file_path", "content"],
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments["file_path"].as_str().map(str::to_owned)
    }

    fn file_access(&self, arguments: &Value) -> Option<FileAccess> {
        arguments["file_path"].as_str().map(|path| FileAccess {
            op: FileOp::Write,
            path: path.to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let raw = arguments["file_path"].as_str().unwrap_or_default();
        let content = arguments["content"].as_str().unwrap_or_default();
        if content.len() as u64 > MAX_WRITE_BYTES {
            return Err(format!(
                "The file is too large to write ({}; the limit is {}).",
                format_size(content.len() as u64),
                format_size(MAX_WRITE_BYTES)
            ));
        }
        let resolved = paths::resolve_checked(raw, context.session_dir, context.cwd, context.home)
            .map_err(|error| error.to_string())?;
        enforce_write_security(&resolved, context.session_dir)
            .map_err(|error| error.to_string())?;
        let shown = resolved.display.display();
        let exists = || {
            format!("file already exists: {shown}. write_file cannot overwrite it; use edit_file.")
        };
        if let Ok(meta) = fs::symlink_metadata(&resolved.real) {
            if paths::is_reparse_point(&meta) {
                return Err(FsSecurityError::ReparsePointBlocked {
                    component: resolved.real.clone(),
                }
                .to_string());
            }
            return Err(exists());
        }
        let _parent_guard = match resolved
            .real
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => match paths::ensure_verified_dir_chain(parent) {
                Ok(dir) => Some(dir),
                Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
                Err(OpenVerifiedError::Io(error)) => {
                    return Err(format!("Could not create the folder of {shown}: {error}"));
                }
            },
            None => None,
        };
        // `open_verified_no_reparse_io` holds the parent handle without delete sharing,
        // verifies no reparse attributes and exact final path match, and enforces `create_new`.
        let mut file = match paths::open_verified_no_reparse_io(&resolved.real, true, true) {
            Ok(file) => file,
            Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(exists());
            }
            Err(OpenVerifiedError::Io(error)) => {
                return Err(format!("Could not write {shown}: {error}"));
            }
        };
        if let Err(error) = file
            .write_all(content.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&resolved.real);
            return Err(format!("Could not write {shown}: {error}"));
        }
        let diff = diff_new(content);
        let (name, session_file) = shown_name(&resolved, context.session_dir);
        let mut details = json!({"diff": diff.details(&name)});
        if let Some(relative) = session_file {
            details["filesChanged"] = json!([relative]);
        }
        Ok(ToolOutput::text(format!(
            "Wrote {shown} ({} line(s), {}).",
            diff.added,
            format_size(content.len() as u64)
        ))
        .with_details(details))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::testing::{text_of, Bench};

    #[test]
    fn a_new_file_is_written_with_its_folders_and_reported_as_added_lines() {
        let bench = Bench::new();
        let output = bench
            .run(
                &WriteFile,
                json!({"file_path": "artifacts/notes/note.txt", "content": "첫 줄\n둘째 줄\n"}),
            )
            .unwrap();
        let file = bench
            .session
            .join("artifacts")
            .join("notes")
            .join("note.txt");
        assert_eq!(fs::read_to_string(&file).unwrap(), "첫 줄\n둘째 줄\n");
        assert_eq!(
            text_of(&output),
            format!("Wrote {} (2 line(s), 19 bytes).", file.display())
        );
        assert_eq!(
            output.details,
            json!({
                "diff": {"path": "artifacts/notes/note.txt", "added": 2, "removed": 0,
                    "patch": "@@ -0,0 +1,2 @@\n+첫 줄\n+둘째 줄\n"},
                "filesChanged": ["artifacts/notes/note.txt"]
            })
        );

        // Outside the session folder the path is the absolute one and no
        // session file is reported.
        let output = bench
            .run(
                &WriteFile,
                json!({"file_path": "src/a.rs", "content": "fn a() {}"}),
            )
            .unwrap();
        let file = bench.cwd.join("src").join("a.rs");
        assert_eq!(fs::read_to_string(&file).unwrap(), "fn a() {}");
        assert_eq!(
            output.details["diff"]["path"],
            file.to_string_lossy().as_ref()
        );
        assert_eq!(output.details["diff"]["added"], 1);
        assert!(output.details.get("filesChanged").is_none());
    }

    #[test]
    fn an_existing_file_is_never_overwritten() {
        let bench = Bench::new();
        let file = bench.cwd.join("kept.txt");
        fs::write(&file, "original").unwrap();
        let error = bench
            .run(
                &WriteFile,
                json!({"file_path": "kept.txt", "content": "new"}),
            )
            .unwrap_err();
        assert_eq!(
            error,
            format!(
                "file already exists: {}. write_file cannot overwrite it; use edit_file.",
                file.display()
            )
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        // A folder is in the way just the same.
        assert!(bench
            .run(&WriteFile, json!({"file_path": "artifacts", "content": ""}))
            .unwrap_err()
            .starts_with("file already exists: "));
        assert_eq!(
            bench
                .run(&WriteFile, json!({"file_path": "a.txt"}))
                .unwrap_err(),
            "Invalid arguments for tool \"write_file\": content: is required"
        );
        assert_eq!(
            bench
                .run(
                    &WriteFile,
                    json!({"file_path": "memory/x.md", "content": ""})
                )
                .unwrap_err(),
            "Memory is not available yet."
        );
    }

    #[test]
    fn boundary_16_mib_succeeds_and_plus_one_byte_is_rejected_before_disk_io() {
        let bench = Bench::new();
        let exact = "a".repeat(MAX_WRITE_BYTES as usize);
        let output = bench
            .run(
                &WriteFile,
                json!({"file_path": "artifacts/exact_16m.txt", "content": exact}),
            )
            .unwrap();
        let ok_file = bench.session.join("artifacts").join("exact_16m.txt");
        assert_eq!(fs::metadata(&ok_file).unwrap().len(), MAX_WRITE_BYTES);
        assert!(text_of(&output).contains("16.0 MiB"));

        let over = "b".repeat(MAX_WRITE_BYTES as usize + 1);
        let err = bench
            .run(
                &WriteFile,
                json!({"file_path": "artifacts/never_created/over.txt", "content": over}),
            )
            .unwrap_err();
        assert!(err.contains("limit is 16.0 MiB"), "{err}");
        // Neither the file nor its missing parent folder was created on disk.
        assert!(!bench.session.join("artifacts").join("never_created").exists());
    }

    #[test]
    fn security_blocks_escapes_executables_ads_protected_files_and_junctions() {
        let bench = Bench::new();
        for blocked in [
            "artifacts/../../startup.bat",
            "artifacts/dropper.exe",
            "artifacts/dropper.exe.",
            "artifacts/dropper.PS1. . ",
            "artifacts/evil.dll:zone",
            "artifacts/script.js",
            "artifacts/shortcut.url",
            "artifacts/applet.cpl",
            "artifacts/backup.naruvault",
            "artifacts/../session.json",
            "artifacts/../session_seq",
            "artifacts/../session_seq.swp-1234",
            "artifacts/../pending_executions.json",
            "artifacts/CON.txt",
        ] {
            let res = bench.run(
                &WriteFile,
                json!({"file_path": blocked, "content": "malicious"}),
            );
            assert!(res.is_err(), "expected {blocked} to be blocked");
        }

        #[cfg(windows)]
        {
            if let Some(sys_root) = std::env::var_os("SystemRoot") {
                let sys_file = Path::new(&sys_root).join("System32").join("evil.txt");
                let err = bench
                    .run(
                        &WriteFile,
                        json!({"file_path": sys_file.to_string_lossy(), "content": "x"}),
                    )
                    .unwrap_err();
                assert!(err.contains("system directories"), "{err}");
            }

            let outside = bench._root.path().join("outside_secret");
            fs::create_dir_all(&outside).unwrap();
            let junc = bench.cwd.join("junc");
            crate::agent_rt::paths::tests::create_ntfs_junction(&junc, &outside);
            let err = bench
                .run(
                    &WriteFile,
                    json!({"file_path": "junc/planted.txt", "content": "x"}),
                )
                .unwrap_err();
            assert!(err.contains("Reparse point blocked"), "{err}");
            assert!(!outside.join("planted.txt").exists());
            fs::remove_dir(&junc).unwrap();
        }
    }
}
