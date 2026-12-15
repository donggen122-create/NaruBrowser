//! `list_dir`: bounded, sorted directory listing without following reparse
//! points and with credential/vault file masking.

use super::{format_size, FileAccess, Tool, ToolContext, ToolOutput};
use crate::agent_rt::attachments::STAGING_DIR;
use crate::agent_rt::paths::{
    self, compare_key, FsSecurityError, OpenVerifiedError, ResolvedPath,
};
use crate::agent_rt::permission::{has_ntfs_ads, is_protected_name, is_system_directory, FileOp};
use crate::agent_rt::session::SESSIONS_DIR;
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::Path;

pub const LIST_DIR: &str = "list_dir";
/// Hard cap on the number of entries returned per `list_dir` call.
pub const MAX_DIR_ENTRIES: usize = 500;
/// Defensive upper bound on raw directory entries scanned before stopping.
const MAX_SCAN_ENTRIES: usize = 50_000;

const DESCRIPTION: &str = "List the entries of a directory sorted by name without following \
    symbolic links or junctions. Returns up to 500 entries with each entry's name, kind \
    (\"file\", \"dir\", or \"[reparse-blocked]\"), byte size for files, and whether the listing \
    was truncated. Relative paths starting with artifacts/, attachments/ or tmp/ belong to the \
    session folder; other relative paths are resolved from the working directory.";

pub struct ListDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Dir,
    ReparseBlocked,
}

impl EntryKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::ReparseBlocked => "[reparse-blocked]",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirItem {
    name: String,
    kind: EntryKind,
    size: Option<u64>,
}

fn is_hidden_entry(name: &str, meta: &fs::Metadata, is_reparse: bool) -> bool {
    if name.starts_with('.') {
        return true;
    }
    if is_reparse {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    let _ = meta;
    false
}

fn is_masked_entry(name: &str, dir_real: &Path, session_dir: &Path) -> bool {
    if is_protected_name(name) {
        return true;
    }
    let lower = name.trim_end_matches(['.', ' ']).to_lowercase();
    if lower.starts_with(".naru-fs-") || lower.contains(".tmp-") || lower.contains(".swp-") {
        return true;
    }
    // Mask `<account_root>/openai`, `<account_root>/claude`, and `<data_dir>/ai-staging`.
    if let Some(sessions_parent) = session_dir.parent() {
        let sessions_name = sessions_parent
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase());
        if sessions_name.as_deref() == Some(SESSIONS_DIR) {
            if let Some(account_root) = sessions_parent.parent() {
                if compare_key(dir_real) == compare_key(&paths::real_path(account_root))
                    && matches!(lower.as_str(), "openai" | "claude")
                {
                    return true;
                }
                if let Some(data_dir) = account_root.parent() {
                    if compare_key(dir_real) == compare_key(&paths::real_path(data_dir))
                        && lower == STAGING_DIR
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn enforce_list_security(
    resolved: &ResolvedPath,
    session_dir: &Path,
) -> Result<(), FsSecurityError> {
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
                reason: "Protected credential or vault paths cannot be listed.",
            });
        }
    }
    // Block listing inside `<account_root>/openai`, `<account_root>/claude`, or `ai-staging`.
    if let Some(sessions_parent) = session_dir.parent() {
        if sessions_parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(SESSIONS_DIR))
        {
            if let Some(account_root) = sessions_parent.parent() {
                let real_key = compare_key(&resolved.real);
                for secret_dir in ["openai", "claude"] {
                    let secret_key =
                        compare_key(&paths::real_path(&account_root.join(secret_dir)));
                    if paths::key_within(&real_key, &secret_key) {
                        return Err(FsSecurityError::ProtectedPathBlocked {
                            reason: "Protected credential directories cannot be listed.",
                        });
                    }
                }
                if let Some(data_dir) = account_root.parent() {
                    let staging_key =
                        compare_key(&paths::real_path(&data_dir.join(STAGING_DIR)));
                    if paths::key_within(&real_key, &staging_key) {
                        return Err(FsSecurityError::ProtectedPathBlocked {
                            reason: "Protected staging directories cannot be listed.",
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

impl Tool for ListDir {
    fn name(&self) -> &str {
        LIST_DIR
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The directory to list (defaults to \".\")."
                },
                "include_hidden": {
                    "type": "boolean",
                    "description": "Whether to include dotfiles and hidden entries (defaults to false)."
                }
            },
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        Some(
            arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_owned(),
        )
    }

    fn file_access(&self, arguments: &Value) -> Option<FileAccess> {
        Some(FileAccess {
            op: FileOp::Read,
            path: arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let raw = arguments
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(".");
        let include_hidden = arguments
            .get("include_hidden")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let resolved = paths::resolve_checked(raw, context.session_dir, context.cwd, context.home)
            .map_err(|error| error.to_string())?;
        enforce_list_security(&resolved, context.session_dir)
            .map_err(|error| error.to_string())?;

        let shown = resolved.display.as_path();
        let dir_guard = match paths::open_dir_verified_no_reparse_io(&resolved.real) {
            Ok(dir) => dir,
            Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(format!("Directory not found: {}", shown.display()));
            }
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::NotADirectory => {
                return Err(format!("{} is a file, not a directory.", shown.display()));
            }
            Err(OpenVerifiedError::Io(error)) => {
                if fs::symlink_metadata(&resolved.real).is_ok_and(|meta| meta.is_file()) {
                    return Err(format!("{} is a file, not a directory.", shown.display()));
                }
                return Err(format!("Could not list {}: {error}", shown.display()));
            }
        };
        let guard_id =
            paths::file_handle_identity(&dir_guard).map_err(|error| error.to_string())?;

        let reader = fs::read_dir(&resolved.real)
            .map_err(|error| format!("Could not list {}: {error}", shown.display()))?;
        let post_open_guard =
            paths::open_dir_verified_no_reparse(&resolved.real).map_err(|error| error.to_string())?;
        if paths::file_handle_identity(&post_open_guard).map_err(|error| error.to_string())?
            != guard_id
        {
            return Err(FsSecurityError::HandleIdentityMismatch.to_string());
        }
        drop(post_open_guard);

        let mut items = Vec::new();
        let mut scan_capped = false;
        for (scanned, entry_res) in reader.enumerate() {
            if scanned >= MAX_SCAN_ENTRIES {
                scan_capped = true;
                break;
            }
            let entry = entry_res
                .map_err(|error| format!("Could not read entry in {}: {error}", shown.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_masked_entry(&name, &resolved.real, context.session_dir) {
                continue;
            }
            // Never follow links: always inspect `symlink_metadata`.
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => continue,
            };
            let is_reparse = paths::is_reparse_point(&meta);
            if !include_hidden && is_hidden_entry(&name, &meta, is_reparse) {
                continue;
            }
            let (kind, size) = if is_reparse {
                (EntryKind::ReparseBlocked, None)
            } else if meta.is_dir() {
                (EntryKind::Dir, None)
            } else {
                (EntryKind::File, Some(meta.len()))
            };
            items.push(DirItem { name, kind, size });
        }
        // Keep `dir_guard` alive across the entire directory traversal so the
        // directory cannot be renamed or swapped while entries are read.
        drop(dir_guard);

        items.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.name.cmp(&right.name))
        });

        let total_visible = items.len();
        let mut truncated = scan_capped;
        if items.len() > MAX_DIR_ENTRIES {
            items.truncate(MAX_DIR_ENTRIES);
            truncated = true;
        }

        let shown_str = shown.to_string_lossy().into_owned();
        if items.is_empty() {
            return Ok(ToolOutput::text("[The directory is empty.]").with_details(json!({
                "path": shown_str,
                "entries": [],
                "totalEntries": 0,
                "truncated": truncated,
            })));
        }

        let mut lines = Vec::with_capacity(items.len());
        let mut details_entries = Vec::with_capacity(items.len());
        for item in &items {
            match item.kind {
                EntryKind::Dir => {
                    lines.push(format!("{}/ [dir]", item.name));
                    details_entries.push(json!({
                        "name": item.name,
                        "kind": item.kind.as_str(),
                    }));
                }
                EntryKind::ReparseBlocked => {
                    lines.push(format!("{} [reparse-blocked]", item.name));
                    details_entries.push(json!({
                        "name": item.name,
                        "kind": item.kind.as_str(),
                    }));
                }
                EntryKind::File => {
                    let bytes = item.size.unwrap_or(0);
                    lines.push(format!("{} [file] ({})", item.name, format_size(bytes)));
                    details_entries.push(json!({
                        "name": item.name,
                        "kind": item.kind.as_str(),
                        "size": bytes,
                    }));
                }
            }
        }

        let mut text = lines.join("\n");
        if truncated {
            text.push_str(&format!(
                "\n\n[Showing first {} of {} entries (truncated).]",
                items.len(),
                total_visible
            ));
        }

        Ok(ToolOutput::text(text).with_details(json!({
            "path": shown_str,
            "entries": details_entries,
            "totalEntries": total_visible,
            "truncated": truncated,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::testing::{text_of, Bench};

    fn list(bench: &Bench, arguments: Value) -> Result<ToolOutput, String> {
        bench.run(&ListDir, arguments)
    }

    #[test]
    fn happy_path_sorts_entries_formats_sizes_and_filters_hidden() {
        let bench = Bench::new();
        fs::create_dir_all(bench.cwd.join("src")).unwrap();
        fs::write(bench.cwd.join("b_note.txt"), "hello").unwrap();
        fs::write(bench.cwd.join("A_readme.md"), "1234567890").unwrap();
        fs::write(bench.cwd.join(".env.example"), "PORT=3000").unwrap();

        // Default (`path` omitted -> ".", `include_hidden` omitted -> false)
        let out = list(&bench, json!({})).unwrap();
        let text = text_of(&out);
        assert_eq!(
            text,
            "A_readme.md [file] (10 bytes)\nb_note.txt [file] (5 bytes)\nsrc/ [dir]"
        );
        assert_eq!(out.details["truncated"], false);
        assert_eq!(out.details["totalEntries"], 3);
        assert_eq!(out.details["entries"][0]["name"], "A_readme.md");
        assert_eq!(out.details["entries"][0]["kind"], "file");
        assert_eq!(out.details["entries"][0]["size"], 10);
        assert_eq!(out.details["entries"][2]["name"], "src");
        assert_eq!(out.details["entries"][2]["kind"], "dir");

        // With `include_hidden: true`, dotfile appears first in sorted order.
        let with_hidden = list(&bench, json!({"path": ".", "include_hidden": true})).unwrap();
        assert_eq!(with_hidden.details["totalEntries"], 4);
        assert_eq!(with_hidden.details["entries"][0]["name"], ".env.example");

        // Empty session artifacts directory.
        let empty = list(&bench, json!({"path": "artifacts"})).unwrap();
        assert_eq!(text_of(&empty), "[The directory is empty.]");
        assert_eq!(empty.details["truncated"], false);
        assert_eq!(empty.details["totalEntries"], 0);
    }

    #[test]
    fn boundary_500_entries_not_truncated_and_650_entries_truncated_at_500() {
        let bench = Bench::new();
        let exact_dir = bench.cwd.join("exact_500");
        fs::create_dir_all(&exact_dir).unwrap();
        for idx in 0..MAX_DIR_ENTRIES {
            fs::write(exact_dir.join(format!("item_{idx:04}.txt")), "x").unwrap();
        }
        let exact_out = list(&bench, json!({"path": "exact_500"})).unwrap();
        assert_eq!(exact_out.details["truncated"], false);
        assert_eq!(exact_out.details["totalEntries"], 500);
        assert_eq!(
            exact_out.details["entries"].as_array().unwrap().len(),
            MAX_DIR_ENTRIES
        );

        let large_dir = bench.cwd.join("large_650");
        fs::create_dir_all(&large_dir).unwrap();
        for idx in (0..650).rev() {
            fs::write(large_dir.join(format!("f_{idx:04}.txt")), "x").unwrap();
        }
        let trunc_out = list(&bench, json!({"path": "large_650"})).unwrap();
        assert_eq!(trunc_out.details["truncated"], true);
        assert_eq!(trunc_out.details["totalEntries"], 650);
        let returned = trunc_out.details["entries"].as_array().unwrap();
        assert_eq!(returned.len(), MAX_DIR_ENTRIES);
        assert_eq!(returned[0]["name"], "f_0000.txt");
        assert_eq!(returned[499]["name"], "f_0499.txt");
        assert!(text_of(&trunc_out).contains("Showing first 500 of 650 entries"));
    }

    #[test]
    fn error_path_rejects_missing_dir_regular_file_and_bad_arguments() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("plain.txt"), "hi").unwrap();

        assert!(list(&bench, json!({"path": "no_such_dir"}))
            .unwrap_err()
            .starts_with("Directory not found: "));
        assert!(list(&bench, json!({"path": "plain.txt"}))
            .unwrap_err()
            .ends_with("is a file, not a directory."));
        assert!(list(&bench, json!({"path": ""}))
            .unwrap_err()
            .contains("must have at least 1 character(s)"));
        assert!(list(&bench, json!({"unknown": true}))
            .unwrap_err()
            .contains("is not a known argument"));
    }

    #[test]
    fn security_masks_protected_files_marks_reparse_entries_and_blocks_escapes() {
        let bench = Bench::new();
        fs::write(bench.cwd.join("visible.txt"), "ok").unwrap();
        // Protected secrets that must NEVER appear in listing output even with `include_hidden: true`.
        for secret in [
            "vault.naruvault",
            "account.dpapi",
            "mcp-secrets.dpapi.corrupt-1",
            ".credentials.json",
            "Cookies",
            "Cookies-journal",
            "Login Data",
            "Local State",
            ".naru-fs-temp",
            "visible.txt.tmp-123",
        ] {
            fs::write(bench.cwd.join(secret), "secret").unwrap();
        }

        #[cfg(windows)]
        let junc = {
            let target = bench._root.path().join("external_target");
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("leak.txt"), "do-not-follow").unwrap();
            let link = bench.cwd.join("linked_out");
            crate::agent_rt::paths::tests::create_ntfs_junction(&link, &target);
            Some(link)
        };

        let out = list(&bench, json!({"path": ".", "include_hidden": true})).unwrap();
        let text = text_of(&out);
        for forbidden in [
            "naruvault",
            "dpapi",
            ".credentials.json",
            "Cookies",
            "Login Data",
            "Local State",
            ".naru-fs-",
            ".tmp-",
            "leak.txt",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden} in {text}");
        }
        assert!(text.contains("visible.txt [file] (2 bytes)"));

        #[cfg(windows)]
        if let Some(junc) = junc {
            assert!(
                text.contains("linked_out [reparse-blocked]"),
                "expected [reparse-blocked] in {text}"
            );
            let entries = out.details["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0]["name"], "linked_out");
            assert_eq!(entries[0]["kind"], "[reparse-blocked]");
            assert!(entries[0].get("size").is_none());

            // Directly listing the junction itself or beneath it is blocked as ReparsePointBlocked!
            let direct_err = list(&bench, json!({"path": "linked_out"})).unwrap_err();
            assert!(direct_err.contains("Reparse point blocked"), "{direct_err}");
            fs::remove_dir(&junc).unwrap();
        }

        // Session escape and OS system directory are blocked.
        assert!(list(&bench, json!({"path": "artifacts/../../work"})).is_err());
        #[cfg(windows)]
        if let Some(sys_root) = std::env::var_os("SystemRoot") {
            let err = list(&bench, json!({"path": Path::new(&sys_root).to_string_lossy()}))
                .unwrap_err();
            assert!(err.contains("system directories"), "{err}");
        }
    }
}
