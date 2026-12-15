//! `edit_file`: exact replacements, all found in the file as it was
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4).

use super::diff::diff;
use super::write_file::{enforce_write_security, shown_name};
use super::{format_size, FileAccess, Tool, ToolContext, ToolOutput};
use crate::agent_rt::paths::{self, OpenVerifiedError};
use crate::agent_rt::permission::FileOp;
use crate::ai_workspace::replace_file;
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read, Write};

/// A file larger than this is not edited: the whole file is held in memory
/// three times over while it is.
pub const MAX_EDIT_BYTES: u64 = 16 * 1024 * 1024;

const DESCRIPTION: &str = "Change an existing text file by exact replacement. Every `old_text` \
    is searched in the file as it is before this call, must occur exactly once and must not \
    overlap another edit; all replacements are then applied together. Copy `old_text` from the \
    file exactly, including indentation, and include enough surrounding text to make it unique. \
    `append_text` adds text at the end of the file. The byte order mark and the line endings of \
    the file are kept.";

pub struct EditFile;

fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Whether the file ends its lines with CR LF: the first line end decides.
fn uses_crlf(text: &str) -> bool {
    match text.find('\n') {
        Some(at) => at > 0 && text.as_bytes()[at - 1] == b'\r',
        None => false,
    }
}

struct Replacement {
    index: usize,
    start: usize,
    end: usize,
    new_text: String,
}

/// Where `needle` is first found in `text` and how often it is there.
/// Occurrences that overlap each other count as well: `aa` is twice in `aaa`.
fn occurrences(text: &str, needle: &str) -> (Option<usize>, usize) {
    let mut first = None;
    let mut count = 0;
    let mut from = 0;
    while let Some(at) = text[from..].find(needle) {
        let at = from + at;
        first.get_or_insert(at);
        count += 1;
        // The next search begins one character further.
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    (first, count)
}

/// Finds every edit in `original` and applies them all at once.
fn apply(
    original: &str,
    edits: &[Value],
    append: Option<&str>,
    shown: &str,
) -> Result<String, String> {
    let mut found = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        let old_text = to_lf(edit["old_text"].as_str().unwrap_or_default());
        let new_text = to_lf(edit["new_text"].as_str().unwrap_or_default());
        if old_text.is_empty() {
            return Err(format!("edits[{index}].old_text must not be empty."));
        }
        let (first, count) = occurrences(original, &old_text);
        let Some(start) = first else {
            return Err(format!(
                "edits[{index}].old_text was not found in {shown}. It must match the file \
                 exactly, including whitespace and line breaks."
            ));
        };
        if count > 1 {
            return Err(format!(
                "edits[{index}].old_text occurs {count} times in {shown}. It must occur \
                 exactly once: add surrounding text to make it unique."
            ));
        }
        found.push(Replacement {
            index,
            start,
            end: start + old_text.len(),
            new_text,
        });
    }
    found.sort_by_key(|replacement| replacement.start);
    for pair in found.windows(2) {
        if pair[1].start < pair[0].end {
            let (first, second) = (
                pair[0].index.min(pair[1].index),
                pair[0].index.max(pair[1].index),
            );
            return Err(format!(
                "edits[{first}] and edits[{second}] overlap. Merge them into one edit."
            ));
        }
    }
    let mut result = String::with_capacity(original.len());
    let mut at = 0;
    for replacement in &found {
        result.push_str(&original[at..replacement.start]);
        result.push_str(&replacement.new_text);
        at = replacement.end;
    }
    result.push_str(&original[at..]);
    if let Some(append) = append {
        result.push_str(&to_lf(append));
    }
    Ok(result)
}

impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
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
                    "description": "The file to change."
                },
                "edits": {
                    "type": "array",
                    "description": "The replacements. Each is searched in the original file.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_text": {
                                "type": "string", "minLength": 1,
                                "description": "The exact text to replace. It must occur once."
                            },
                            "new_text": {
                                "type": "string",
                                "description": "The text that takes its place."
                            }
                        },
                        "required": ["old_text", "new_text"],
                        "additionalProperties": false
                    }
                },
                "append_text": {
                    "type": "string",
                    "description": "Text to add at the end of the file."
                }
            },
            "required": ["path", "edits"],
            "additionalProperties": false
        })
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments["path"].as_str().map(str::to_owned)
    }

    fn file_access(&self, arguments: &Value) -> Option<FileAccess> {
        arguments["path"].as_str().map(|path| FileAccess {
            op: FileOp::Write,
            path: path.to_owned(),
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let raw = arguments["path"].as_str().unwrap_or_default();
        let edits = arguments["edits"].as_array().cloned().unwrap_or_default();
        let append = arguments["append_text"]
            .as_str()
            .filter(|text| !text.is_empty());
        if edits.is_empty() && append.is_none() {
            return Err("Nothing to do: give at least one edit or append_text.".into());
        }
        let resolved = paths::resolve_checked(raw, context.session_dir, context.cwd, context.home)
            .map_err(|error| error.to_string())?;
        enforce_write_security(&resolved, context.session_dir)
            .map_err(|error| error.to_string())?;
        let shown = resolved.display.display().to_string();
        let mut target_file = match paths::open_verified_no_reparse_io(&resolved.real, false, false)
        {
            Ok(file) => file,
            Err(OpenVerifiedError::Security(sec)) => return Err(sec.to_string()),
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(format!(
                    "File not found: {shown}. Create a new file with write_file."
                ));
            }
            Err(OpenVerifiedError::Io(error)) if error.kind() == io::ErrorKind::IsADirectory => {
                return Err(format!("{shown} is a folder, not a file."));
            }
            Err(OpenVerifiedError::Io(error)) => {
                return Err(format!("Could not read {shown}: {error}"));
            }
        };
        let initial_identity =
            paths::file_handle_identity(&target_file).map_err(|error| error.to_string())?;
        let metadata = target_file
            .metadata()
            .map_err(|error| format!("Could not read {shown}: {error}"))?;
        if metadata.is_dir() {
            return Err(format!("{shown} is a folder, not a file."));
        }
        if metadata.len() > MAX_EDIT_BYTES {
            return Err(format!(
                "The file is too large to edit ({}; the limit is {}).",
                format_size(metadata.len()),
                format_size(MAX_EDIT_BYTES)
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        (&mut target_file)
            .take(MAX_EDIT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Could not read {shown}: {error}"))?;
        drop(target_file);
        if bytes.len() as u64 > MAX_EDIT_BYTES {
            return Err(format!(
                "The file is too large to edit ({}; the limit is {}).",
                format_size(bytes.len() as u64),
                format_size(MAX_EDIT_BYTES)
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| format!("{shown} is not UTF-8 text and cannot be edited."))?;
        let (bom, body) = match text.strip_prefix('\u{feff}') {
            Some(body) => ("\u{feff}", body),
            None => ("", text.as_str()),
        };
        let crlf = uses_crlf(body);
        let original = to_lf(body);
        let edited = apply(&original, &edits, append, &shown)?;
        if edited == original {
            return Err("The edits did not change the file.".into());
        }
        let mut output = String::with_capacity(bom.len() + edited.len());
        output.push_str(bom);
        if crlf {
            output.push_str(&edited.replace('\n', "\r\n"));
        } else {
            output.push_str(&edited);
        }
        if output.len() as u64 > MAX_EDIT_BYTES {
            return Err(format!(
                "The edited file is too large ({}; the limit is {}).",
                format_size(output.len() as u64),
                format_size(MAX_EDIT_BYTES)
            ));
        }

        // The new content is written beside the file and put in its place in
        // one step, with both the temporary file and the target verified
        // against reparse points while the parent directory is held open.
        let temporary = resolved.real.with_file_name(format!(
            "{}.tmp-{}",
            resolved
                .real
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            crate::agent_rt::clock::short_id(context.ids)
        ));
        let commit = (|| -> Result<(), String> {
            let _parent_guard = resolved
                .real
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(paths::open_dir_verified_no_reparse)
                .transpose()
                .map_err(|error| error.to_string())?;
            let mut temp_file = paths::open_verified_no_reparse(&temporary, true, true)
                .map_err(|error| error.to_string())?;
            temp_file
                .write_all(output.as_bytes())
                .and_then(|()| temp_file.sync_all())
                .map_err(|error| format!("Could not write {shown}: {error}"))?;
            drop(temp_file);

            // Verify target file identity matches the file originally read before atomic replace.
            let pre_target = paths::open_verified_no_reparse(&resolved.real, false, false)
                .map_err(|error| error.to_string())?;
            let pre_identity =
                paths::file_handle_identity(&pre_target).map_err(|error| error.to_string())?;
            if pre_identity != initial_identity {
                return Err(format!(
                    "Could not write {shown}: target file was replaced while editing."
                ));
            }
            drop(pre_target);

            replace_file(&temporary, &resolved.real)
                .map_err(|error| format!("Could not write {shown}: {error}"))?;

            // Verify replaced target handle after atomic replace while parent guard is still held.
            let post_target = paths::open_verified_no_reparse(&resolved.real, false, false)
                .map_err(|error| error.to_string())?;
            drop(post_target);
            Ok(())
        })();
        if let Err(error) = commit {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }

        let diff = diff(&original, &edited);
        let (name, session_file) = shown_name(&resolved, context.session_dir);
        let mut details = json!({"diff": diff.details(&name)});
        if let Some(relative) = session_file {
            details["filesChanged"] = json!([relative]);
        }
        let mut summary = format!("Edited {shown}: {} replacement(s)", edits.len());
        if append.is_some() {
            summary.push_str(" and appended text");
        }
        summary.push_str(&format!(", +{} -{} line(s).", diff.added, diff.removed));
        Ok(ToolOutput::text(summary).with_details(details))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::testing::{text_of, Bench};

    fn edit(bench: &Bench, arguments: Value) -> Result<ToolOutput, String> {
        bench.run(&EditFile, arguments)
    }

    #[test]
    fn every_edit_is_found_in_the_original_and_all_are_applied_together() {
        let bench = Bench::new();
        let file = bench.session.join("artifacts").join("note.txt");
        fs::write(&file, "alpha\nbeta\ngamma\ndelta\n").unwrap();
        let output = edit(
            &bench,
            json!({"path": "artifacts/note.txt", "edits": [
                // The edits need not be in the order of the file.
                {"old_text": "delta", "new_text": "DELTA"},
                {"old_text": "alpha\nbeta", "new_text": "beta\nalpha\nextra"}
            ], "append_text": "omega\n"}),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "beta\nalpha\nextra\ngamma\nDELTA\nomega\n"
        );
        assert_eq!(
            text_of(&output),
            format!(
                "Edited {}: 2 replacement(s) and appended text, +4 -2 line(s).",
                file.display()
            )
        );
        let diff = &output.details["diff"];
        assert_eq!(diff["path"], "artifacts/note.txt");
        assert_eq!(
            (diff["added"].as_u64(), diff["removed"].as_u64()),
            (Some(4), Some(2))
        );
        assert!(diff["patch"]
            .as_str()
            .unwrap()
            .starts_with("@@ -1,4 +1,6 @@\n"));
        assert_eq!(
            output.details["filesChanged"],
            json!(["artifacts/note.txt"])
        );
        // No temporary file is left beside it.
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);

        // An edit that swaps two texts works because both are searched in
        // the original.
        fs::write(&file, "one two").unwrap();
        edit(
            &bench,
            json!({"path": "artifacts/note.txt", "edits": [
                {"old_text": "one", "new_text": "two"}, {"old_text": "two", "new_text": "one"}]}),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "two one");
    }

    #[test]
    fn an_edit_must_match_exactly_once_and_must_not_overlap_another() {
        let bench = Bench::new();
        let file = bench.cwd.join("a.txt");
        let original = "let a = 1;\nlet b = 1;\nlet aaa = 3;\n";
        fs::write(&file, original).unwrap();
        let shown = file.display().to_string();
        let run =
            |edits: Value| edit(&bench, json!({"path": "a.txt", "edits": edits})).unwrap_err();
        assert_eq!(
            run(json!([{"old_text": "let c", "new_text": "x"}])),
            format!(
                "edits[0].old_text was not found in {shown}. It must match the file exactly, \
                 including whitespace and line breaks."
            )
        );
        assert_eq!(
            run(
                json!([{"old_text": "let a = 1;", "new_text": "x"}, {"old_text": " = 1;", "new_text": "x"}])
            ),
            format!(
                "edits[1].old_text occurs 2 times in {shown}. It must occur exactly once: add \
                 surrounding text to make it unique."
            )
        );
        // Occurrences that overlap each other count too.
        assert!(run(json!([{"old_text": "aa", "new_text": "x"}])).contains("occurs 2 times"));
        assert_eq!(
            run(
                json!([{"old_text": "b = 1;\nlet", "new_text": "x"}, {"old_text": "let a = 1;\nlet b", "new_text": "y"}])
            ),
            "edits[0] and edits[1] overlap. Merge them into one edit."
        );
        assert_eq!(
            run(json!([{"old_text": "let b = 1;", "new_text": "let b = 1;"}])),
            "The edits did not change the file."
        );
        assert_eq!(
            run(json!([{"old_text": "", "new_text": "x"}])),
            "Invalid arguments for tool \"edit_file\": edits[0].old_text: must have at least 1 \
             character(s)"
        );
        assert_eq!(
            run(json!([])),
            "Nothing to do: give at least one edit or append_text."
        );
        // Nothing was written by any of them.
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        assert_eq!(
            edit(
                &bench,
                json!({"path": "missing.txt", "edits": [{"old_text": "a", "new_text": "b"}]})
            )
            .unwrap_err(),
            format!(
                "File not found: {}. Create a new file with write_file.",
                bench.cwd.join("missing.txt").display()
            )
        );
    }

    #[test]
    fn the_byte_order_mark_and_crlf_line_ends_are_kept() {
        let bench = Bench::new();
        let file = bench.cwd.join("win.txt");
        fs::write(&file, "\u{feff}first\r\nsecond\r\nthird\r\n").unwrap();
        // The model writes line feeds; the file keeps its own line ends.
        let output = edit(
            &bench,
            json!({"path": "win.txt", "edits": [
                {"old_text": "first\nsecond", "new_text": "1st\n2nd\n2.5"}],
                "append_text": "fourth\n"}),
        )
        .unwrap();
        assert_eq!(
            fs::read(&file).unwrap(),
            "\u{feff}1st\r\n2nd\r\n2.5\r\nthird\r\nfourth\r\n".as_bytes()
        );
        assert_eq!(output.details["diff"]["added"], 4);
        assert_eq!(output.details["diff"]["removed"], 2);
        // The patch is written without carriage returns and without the mark.
        let patch = output.details["diff"]["patch"].as_str().unwrap();
        assert!(!patch.contains('\r') && !patch.contains('\u{feff}'));
        assert!(output.details.get("filesChanged").is_none());

        // An edit given with CR LF matches a file with line feeds as well.
        let unix = bench.cwd.join("unix.txt");
        fs::write(&unix, "a\nb\n").unwrap();
        edit(
            &bench,
            json!({"path": "unix.txt", "edits": [{"old_text": "a\r\nb", "new_text": "c\r\nd"}]}),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&unix).unwrap(), "c\nd\n");

        fs::write(bench.cwd.join("latin1.txt"), b"caf\xe9").unwrap();
        assert!(edit(
            &bench,
            json!({"path": "latin1.txt", "edits": [{"old_text": "caf", "new_text": "x"}]})
        )
        .unwrap_err()
        .ends_with("is not UTF-8 text and cannot be edited."));
    }

    #[test]
    fn boundary_16_mib_result_and_security_blocks_executables_state_and_junctions() {
        let bench = Bench::new();
        let file = bench.session.join("artifacts").join("grow.txt");
        fs::write(&file, "seed").unwrap();

        // Resulting file of 16 MiB + 1 byte is rejected without touching original.
        let over_append = "x".repeat(MAX_EDIT_BYTES as usize - 3);
        let err = edit(
            &bench,
            json!({"path": "artifacts/grow.txt", "edits": [], "append_text": over_append}),
        )
        .unwrap_err();
        assert!(err.contains("limit is 16.0 MiB"), "{err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "seed");

        // Resulting file of exact 16 MiB succeeds.
        let exact_append = "x".repeat(MAX_EDIT_BYTES as usize - 4);
        edit(
            &bench,
            json!({"path": "artifacts/grow.txt", "edits": [], "append_text": exact_append}),
        )
        .unwrap();
        assert_eq!(fs::metadata(&file).unwrap().len(), MAX_EDIT_BYTES);

        // Session state file, executable scripts, and vault files are blocked.
        fs::write(bench.session.join("session.json"), "{}").unwrap();
        fs::write(bench.cwd.join("script.bat"), "@echo off\n").unwrap();
        fs::write(bench.cwd.join("vault.naruvault"), "sealed\n").unwrap();
        for blocked in [
            "artifacts/../session.json",
            "script.bat",
            "script.bat.",
            "vault.naruvault",
            "grow.txt:ads",
        ] {
            let res = edit(
                &bench,
                json!({"path": blocked, "edits": [], "append_text": "\nmore"}),
            );
            assert!(res.is_err(), "expected {blocked} to be blocked");
        }
        assert_eq!(
            fs::read_to_string(bench.session.join("session.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            fs::read_to_string(bench.cwd.join("script.bat")).unwrap(),
            "@echo off\n"
        );

        #[cfg(windows)]
        {
            let outside = bench._root.path().join("outside_edit");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("secret.txt"), "secret").unwrap();
            let junc = bench.cwd.join("junc_edit");
            crate::agent_rt::paths::tests::create_ntfs_junction(&junc, &outside);
            let err = edit(
                &bench,
                json!({"path": "junc_edit/secret.txt", "edits": [{"old_text": "secret", "new_text": "pwned"}]}),
            )
            .unwrap_err();
            assert!(err.contains("Reparse point blocked"), "{err}");
            assert_eq!(
                fs::read_to_string(outside.join("secret.txt")).unwrap(),
                "secret"
            );
            fs::remove_dir(&junc).unwrap();
        }
    }
}
