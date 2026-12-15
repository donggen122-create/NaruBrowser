//! Folder management in `attachments/`, `artifacts/` and `tmp/` of one
//! session, for the REPL `fs.stat`, `fs.lstat`, `fs.access`, `fs.mkdir`,
//! `fs.copyFile`, `fs.rename`, `fs.unlink` and `fs.rm`.
//!
//! The rules are those of `session_files`: a path names an ordinary file or
//! folder below one of the three session folders, never a link, a reparse
//! point, a special file, the staging file of a write or the staging folder
//! of a native download. The three session folders themselves are never
//! changed. Every affected path is judged by the permission evaluator of the
//! session before anything happens (a read for `stat`/`access`, a write for
//! every change), and paths reserved for session state or protected by
//! policy are refused outright.
//!
//! After the approval the path is resolved again while its folders are held
//! (on Windows the session folder and every folder down to the target are
//! open without delete sharing), and it must still be the approved one. A
//! folder that is removed or moved as a whole is first walked: every entry
//! must be an ordinary file or folder that a write may touch, the walk is
//! capped in entries and depth, and only then is anything changed. Errors
//! never carry a path.
use std::{
    fs, io,
    path::{Path, PathBuf, MAIN_SEPARATOR},
    time::UNIX_EPOCH,
};

use serde_json::{json, Value};

use super::run::Run;
use super::session_files::{self, hold_chain, hold_more, plain_new_name, Held, EXISTS};
use super::upload::{self, INVALID};
use super::OpError;
use crate::agent_rt::paths;
use crate::agent_rt::permission::{FileOp, PermissionEvaluator, PermissionRequest, Verdict};
use crate::ai_workspace::{move_new, replace_file};

const MISSING: &str = "ENOENT: no such file or folder in the session.";
const IS_FOLDER: &str = "EISDIR: the path is a folder.";
const NEEDS_RECURSIVE: &str = "EISDIR: the path is a folder. Pass recursive: true to remove it.";
const UNLINK_FOLDER: &str = "EISDIR: fs.unlink removes files only. Use fs.rm with recursive: true.";
const ROOT: &str =
    "The session folders attachments/, artifacts/ and tmp/ themselves cannot be changed.";
const INTO_ITSELF: &str = "A folder cannot be moved into itself.";
const KIND_CLASH: &str = "EEXIST: the destination exists and is not a file a file may replace.";
const SAME_FILE: &str = "The source and the destination are the same file.";
const NO_ACCESS: &str = "EACCES: the file cannot be written.";
const CHANGED: &str = "The file or its folder changed after it was approved.";
const FAILED: &str = "The file system operation failed.";
const UNSAFE: &str =
    "The folder holds a link, a special file or a protected file and cannot be changed as a whole.";
const TOO_BIG: &str =
    "The folder is too large (more than 10000 entries or 32 levels) to change as a whole.";
const RESERVED: &str = "This path is reserved for session state.";
const MAX_RAW: usize = 4096;
/// Entries a folder that is removed or moved as a whole may hold.
const MAX_TREE_ENTRIES: usize = 10_000;
/// Levels of folders below the one that is removed, moved or created.
const MAX_DEPTH: usize = 32;

/// What a path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
}

/// A resolved path: its real form and what is there, if anything.
#[derive(Clone, Debug)]
struct Spot {
    path: PathBuf,
    kind: Option<Kind>,
}

impl Spot {
    fn same(&self, other: &Spot) -> bool {
        self.kind == other.kind && paths::compare_key(&self.path) == paths::compare_key(&other.path)
    }
}

/// Resolves `raw`: an existing ordinary file or folder, or a free plain name
/// in an existing session folder.
fn locate(session: &Path, raw: &str) -> Result<Spot, &'static str> {
    if raw.len() > MAX_RAW {
        return Err(INVALID);
    }
    if let Ok(path) = upload::path(session, raw) {
        return Ok(Spot {
            path,
            kind: Some(Kind::File),
        });
    }
    if let Ok(path) = upload::folder(session, raw) {
        return Ok(Spot {
            path,
            kind: Some(Kind::Folder),
        });
    }
    let (folder, name) = raw.rsplit_once(['/', '\\']).ok_or(INVALID)?;
    if !plain_new_name(name)
        || (folder.eq_ignore_ascii_case("tmp") && upload::download_staging(name))
    {
        return Err(INVALID);
    }
    let path = upload::folder(session, folder)?.join(name);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Spot { path, kind: None }),
        _ => Err(INVALID),
    }
}

/// Whether `path` is one of the three session folders.
fn is_root(session: &Path, path: &Path) -> bool {
    let Ok(session) = session.canonicalize() else {
        return true;
    };
    path.parent()
        .is_some_and(|parent| paths::compare_key(parent) == paths::compare_key(&session))
}

/// Whether `inner` lies below `outer`.
fn below(inner: &Path, outer: &Path) -> bool {
    let outer = paths::compare_key(outer);
    let outer = outer.trim_end_matches(['/', '\\']);
    let inner = paths::compare_key(inner);
    inner.starts_with(&format!("{outer}{MAIN_SEPARATOR}"))
        || inner.starts_with(&format!("{outer}/"))
}

/// `{kind, size, mtimeMs}` of an ordinary file or folder.
fn metadata(path: &Path) -> Result<Value, &'static str> {
    let meta = fs::symlink_metadata(path).map_err(|_| CHANGED)?;
    if upload::link(&meta) {
        return Err(CHANGED);
    }
    let (kind, size) = if meta.is_file() {
        ("file", meta.len())
    } else if meta.is_dir() {
        ("directory", 0)
    } else {
        return Err(CHANGED);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0);
    Ok(json!({"kind": kind, "size": size, "mtimeMs": mtime}))
}

/// The deepest existing folder of `raw` and the plain new names below it
/// that `mkdir` would create, in order. No names: the folder exists.
fn mkdir_plan(session: &Path, raw: &str) -> Result<(PathBuf, Vec<String>), &'static str> {
    if raw.len() > MAX_RAW {
        return Err(INVALID);
    }
    let parts: Vec<&str> = raw.split(['/', '\\']).collect();
    if parts.len() > MAX_DEPTH + 1 {
        return Err(TOO_BIG);
    }
    for keep in (1..=parts.len()).rev() {
        let Ok(base) = upload::folder(session, &parts[..keep].join("/")) else {
            continue;
        };
        let rest = &parts[keep..];
        if let Some(first) = rest.first() {
            if rest.iter().any(|name| !plain_new_name(name))
                || (keep == 1
                    && parts[0].eq_ignore_ascii_case("tmp")
                    && upload::download_staging(first))
            {
                return Err(INVALID);
            }
            match fs::symlink_metadata(base.join(first)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) if rest.len() == 1 => return Err(EXISTS),
                _ => return Err(INVALID),
            }
        }
        return Ok((base, rest.iter().map(|name| (*name).to_owned()).collect()));
    }
    Err(INVALID)
}

/// Creates `names` below `base`, one inside the other, each only while the
/// folders above it are held.
fn make_dirs(session: &Path, base: &Path, names: &[String]) -> Result<(), &'static str> {
    let mut held = hold_chain(session, base)?;
    let mut path = base.to_path_buf();
    for name in names {
        path.push(name);
        fs::create_dir(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                EXISTS
            } else {
                FAILED
            }
        })?;
        hold_more(&mut held, &path)?;
    }
    Ok(())
}

/// A walk of a folder that is removed or moved as a whole.
struct Tree<'g> {
    /// Whether a write may touch the entry.
    guard: &'g dyn Fn(&Path) -> bool,
    seen: usize,
    delete: bool,
}

impl Tree<'_> {
    fn visit(&mut self, held: &mut Held, dir: &Path, depth: usize) -> Result<(), &'static str> {
        if depth > MAX_DEPTH {
            return Err(TOO_BIG);
        }
        let meta = fs::symlink_metadata(dir).map_err(|_| CHANGED)?;
        if upload::link(&meta) || !meta.is_dir() {
            return Err(UNSAFE);
        }
        // On Windows the folder is now real, unlinked and cannot be swapped
        // until it is released.
        hold_more(held, dir).map_err(|_| UNSAFE)?;
        let result = self.entries(held, dir, depth);
        held.pop();
        result?;
        if self.delete {
            fs::remove_dir(dir).map_err(|_| FAILED)?;
        }
        Ok(())
    }

    fn entries(&mut self, held: &mut Held, dir: &Path, depth: usize) -> Result<(), &'static str> {
        let entries = fs::read_dir(dir).map_err(|_| FAILED)?;
        for entry in entries {
            let entry = entry.map_err(|_| FAILED)?;
            self.seen += 1;
            if self.seen > MAX_TREE_ENTRIES {
                return Err(TOO_BIG);
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| CHANGED)?;
            if upload::link(&meta)
                || !(meta.is_file() || meta.is_dir())
                || session_files::is_scratch(&path)
                || !(self.guard)(&path)
            {
                return Err(UNSAFE);
            }
            if meta.is_dir() {
                self.visit(held, &path, depth + 1)?;
            } else if self.delete {
                fs::remove_file(&path).map_err(|_| FAILED)?;
            }
        }
        Ok(())
    }
}

/// Walks the folder without changing anything: every entry must be one a
/// write may touch, within the caps.
fn check_tree(
    session: &Path,
    dir: &Path,
    guard: &dyn Fn(&Path) -> bool,
) -> Result<(), &'static str> {
    let mut held = hold_chain(session, dir.parent().ok_or(INVALID)?)?;
    Tree {
        guard,
        seen: 0,
        delete: false,
    }
    .visit(&mut held, dir, 0)
}

/// Removes the approved file, or the approved folder with everything in
/// it. The folder is walked in full first and nothing is removed when any
/// entry may not be.
fn remove(
    session: &Path,
    raw: &str,
    approved: &Spot,
    guard: &dyn Fn(&Path) -> bool,
) -> Result<(), &'static str> {
    let parent = approved.path.parent().ok_or(INVALID)?;
    let mut held = hold_chain(session, parent)?;
    if !locate(session, raw)?.same(approved) {
        return Err(CHANGED);
    }
    match approved.kind {
        None => Err(MISSING),
        Some(Kind::File) => fs::remove_file(&approved.path).map_err(|_| FAILED),
        Some(Kind::Folder) => {
            if is_root(session, &approved.path) {
                return Err(ROOT);
            }
            for delete in [false, true] {
                Tree {
                    guard,
                    seen: 0,
                    delete,
                }
                .visit(&mut held, &approved.path, 0)?;
            }
            Ok(())
        }
    }
}

/// Whether `source` may be moved to `dest`: a free name, or for a file an
/// existing file it replaces. `Ok(false)`: the two are the same.
fn movable(session: &Path, source: &Spot, dest: &Spot) -> Result<bool, &'static str> {
    let kind = source.kind.ok_or(MISSING)?;
    if is_root(session, &source.path) || is_root(session, &dest.path) {
        return Err(ROOT);
    }
    if paths::compare_key(&source.path) == paths::compare_key(&dest.path) {
        return Ok(false);
    }
    match (kind, dest.kind) {
        (_, None) | (Kind::File, Some(Kind::File)) => {}
        _ => return Err(KIND_CLASH),
    }
    if kind == Kind::Folder && below(&dest.path, &source.path) {
        return Err(INTO_ITSELF);
    }
    Ok(true)
}

/// Moves the approved source to the approved destination while the folders
/// above both are held. A folder is walked first, as for `remove`.
fn move_entry(
    session: &Path,
    (source_raw, source): (&str, &Spot),
    (dest_raw, dest): (&str, &Spot),
    guard: &dyn Fn(&Path) -> bool,
) -> Result<(), &'static str> {
    let mut source_held = hold_chain(session, source.path.parent().ok_or(INVALID)?)?;
    let _dest_held = hold_chain(session, dest.path.parent().ok_or(INVALID)?)?;
    if !locate(session, source_raw)?.same(source) || !locate(session, dest_raw)?.same(dest) {
        return Err(CHANGED);
    }
    if !movable(session, source, dest)? {
        return Ok(());
    }
    if source.kind == Some(Kind::Folder) {
        Tree {
            guard,
            seen: 0,
            delete: false,
        }
        .visit(&mut source_held, &source.path, 0)?;
    }
    let moved = if dest.kind.is_some() {
        // A single, ordinary file only.
        drop(session_files::open_for_read(&dest.path).map_err(|_| CHANGED)?);
        replace_file(&source.path, &dest.path)
    } else {
        move_new(&source.path, &dest.path)
    };
    moved.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            EXISTS
        } else {
            FAILED
        }
    })
}

/// Whether a write may touch `path`: not protected, not session state and
/// not refused by a rule.
fn writable(evaluator: &PermissionEvaluator, path: &Path) -> bool {
    !evaluator.is_protected(path)
        && !evaluator.is_state_file(path)
        && !matches!(
            evaluator.evaluate(&PermissionRequest::File {
                op: FileOp::Write,
                path,
            }),
            Verdict::Deny { .. }
        )
}

fn type_error(message: impl Into<String>) -> OpError {
    OpError::named("TypeError", message)
}

/// A refused path is a `TypeError`, as in `fs.readFile`; what the file
/// system says is an `Error`.
fn fail(message: &'static str) -> OpError {
    if message == INVALID || message == RESERVED {
        type_error(message)
    } else {
        OpError::new(message)
    }
}

fn arg<'a>(a: &'a Value, name: &str) -> Result<&'a str, OpError> {
    a.get(name)
        .and_then(Value::as_str)
        .filter(|text| text.len() <= MAX_RAW)
        .ok_or_else(|| type_error(format!("{name} must be a session path string")))
}

fn flag(a: &Value, name: &str) -> Result<bool, OpError> {
    match a.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(type_error(format!("{name} must be a boolean"))),
    }
}

impl Run<'_> {
    /// The session folder operations of the REPL `fs` module. Every result
    /// but that of `stat`/`lstat` is `null`.
    pub(super) fn session_fs(&mut self, op: &str, a: &Value) -> Result<Value, OpError> {
        match op {
            // Links are refused everywhere, so both describe the entry itself.
            "fs.stat" | "fs.lstat" => self.sfs_stat(a),
            "fs.access" => self.sfs_access(a),
            "fs.mkdir" => self.sfs_mkdir(a),
            "fs.copyFile" => self.sfs_copy_file(a),
            "fs.rename" => self.sfs_rename(a),
            "fs.unlink" => self.sfs_remove(a, false),
            "fs.rm" => self.sfs_remove(a, true),
            _ => Err(type_error(format!("Unknown file operation {op}."))),
        }
    }

    fn sfs_permit(&self, op: FileOp, path: &Path, raw: &str) -> Result<(), OpError> {
        self.permitted(&PermissionRequest::File { op, path }, Path::new(raw))
    }

    fn sfs_not_cancelled(&self) -> Result<(), OpError> {
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        Ok(())
    }

    /// Resolves `raw` and refuses session state and protected paths.
    fn sfs_locate(&self, raw: &str) -> Result<Spot, OpError> {
        let spot = locate(self.env.session_dir, raw).map_err(fail)?;
        let evaluator = self.env.gate.evaluator();
        if evaluator.is_state_file(&spot.path) || evaluator.is_protected(&spot.path) {
            return Err(fail(RESERVED));
        }
        Ok(spot)
    }

    /// An existing entry, judged as a read first when it is missing so that
    /// its absence is told only to who may read there.
    fn sfs_existing(&self, raw: &str) -> Result<(Spot, Kind), OpError> {
        let spot = self.sfs_locate(raw)?;
        match spot.kind {
            Some(kind) => Ok((spot, kind)),
            None => {
                self.sfs_permit(FileOp::Read, &spot.path, raw)?;
                Err(fail(MISSING))
            }
        }
    }

    fn sfs_stat(&mut self, a: &Value) -> Result<Value, OpError> {
        let raw = arg(a, "path")?;
        let (spot, _) = self.sfs_existing(raw)?;
        self.sfs_permit(FileOp::Read, &spot.path, raw)?;
        self.sfs_not_cancelled()?;
        if !self.sfs_locate(raw)?.same(&spot) {
            return Err(fail(CHANGED));
        }
        metadata(&spot.path).map_err(fail)
    }

    /// `mode` is `F_OK` (0), `W_OK` (2), `R_OK` (4) or both (6). Only the
    /// read is asked about; a write is checked against policy and rules
    /// without asking, since nothing is written yet.
    fn sfs_access(&mut self, a: &Value) -> Result<Value, OpError> {
        let raw = arg(a, "path")?;
        let mode = match a.get("mode") {
            None | Some(Value::Null) => 0,
            Some(mode) => mode
                .as_u64()
                .filter(|mode| matches!(mode, 0 | 2 | 4 | 6))
                .ok_or_else(|| type_error("mode must be 0, 2, 4 or 6"))?,
        };
        let (spot, kind) = self.sfs_existing(raw)?;
        self.sfs_permit(FileOp::Read, &spot.path, raw)?;
        self.sfs_not_cancelled()?;
        if !self.sfs_locate(raw)?.same(&spot) {
            return Err(fail(CHANGED));
        }
        if mode & 2 != 0 {
            self.sfs_permit(FileOp::Write, &spot.path, raw)?;
            let evaluator = self.env.gate.evaluator();
            let read_only = kind == Kind::File
                && fs::symlink_metadata(&spot.path)
                    .map(|meta| meta.permissions().readonly())
                    .unwrap_or(true);
            if read_only || !writable(&evaluator, &spot.path) {
                return Err(fail(NO_ACCESS));
            }
        }
        Ok(Value::Null)
    }

    fn sfs_mkdir(&mut self, a: &Value) -> Result<Value, OpError> {
        let raw = arg(a, "path")?;
        let recursive = flag(a, "recursive")?;
        let session = self.env.session_dir;
        let (base, names) = mkdir_plan(session, raw).map_err(fail)?;
        let target = names
            .iter()
            .fold(base.clone(), |path, name| path.join(name));
        let evaluator = self.env.gate.evaluator();
        if evaluator.is_state_file(&target) || evaluator.is_protected(&target) {
            return Err(fail(RESERVED));
        }
        if names.is_empty() {
            // Exists already: nothing to do with `recursive`, as in Node.
            self.sfs_permit(FileOp::Read, &target, raw)?;
            return if recursive {
                Ok(Value::Null)
            } else {
                Err(fail(EXISTS))
            };
        }
        if names.len() > 1 && !recursive {
            self.sfs_permit(FileOp::Read, &base, raw)?;
            return Err(fail(MISSING));
        }
        let mut planned = base.clone();
        for name in &names {
            planned.push(name);
            self.sfs_write_permission(&planned)?;
        }
        self.sfs_not_cancelled()?;
        // Plan again while the existing folders are held.
        let _held = hold_chain(session, &base).map_err(fail)?;
        let again = mkdir_plan(session, raw).map_err(fail)?;
        if paths::compare_key(&again.0) != paths::compare_key(&base) || again.1 != names {
            return Err(fail(CHANGED));
        }
        make_dirs(session, &base, &names).map_err(fail)?;
        Ok(Value::Null)
    }

    fn sfs_copy_file(&mut self, a: &Value) -> Result<Value, OpError> {
        let source_raw = arg(a, "src")?;
        let dest_raw = arg(a, "dest")?;
        let exclusive = flag(a, "exclusive")?;
        let session = self.env.session_dir;
        let (_, kind) = self.sfs_existing(source_raw)?;
        if kind == Kind::Folder {
            return Err(fail(IS_FOLDER));
        }
        let dest_spot = self.sfs_locate(dest_raw)?;
        if dest_spot.kind == Some(Kind::Folder) {
            return Err(fail(if is_root(session, &dest_spot.path) {
                ROOT
            } else {
                IS_FOLDER
            }));
        }
        let source = session_files::resolve(session, source_raw, false).map_err(fail)?;
        let dest = session_files::resolve(session, dest_raw, true).map_err(fail)?;
        if paths::compare_key(&source) == paths::compare_key(&dest) {
            return Err(fail(SAME_FILE));
        }
        self.sfs_permit(FileOp::Read, &source, source_raw)?;
        self.sfs_permit(FileOp::Write, &dest, dest_raw)?;
        self.sfs_not_cancelled()?;
        session_files::copy(session, (source_raw, &source), (dest_raw, &dest), exclusive)
            .map_err(fail)?;
        self.sfs_note_artifact(&dest);
        Ok(Value::Null)
    }

    /// Obtain every child permission before removing or moving a directory.
    /// A second walk accepts only the paths in this snapshot.
    fn sfs_tree_permissions(
        &self,
        source: &Spot,
        destination: Option<&Path>,
    ) -> Result<std::collections::HashSet<PathBuf>, OpError> {
        let found = std::cell::RefCell::new(std::collections::HashSet::new());
        if source.kind == Some(Kind::Folder) {
            check_tree(self.env.session_dir, &source.path, &|path| {
                found.borrow_mut().insert(path.to_owned());
                true
            })
            .map_err(fail)?;
        }
        let found = found.into_inner();
        for path in &found {
            self.sfs_write_permission(path)?;
            if let Some(dest) = destination {
                let relative = path.strip_prefix(&source.path).map_err(|_| fail(CHANGED))?;
                self.sfs_write_permission(&dest.join(relative))?;
            }
        }
        Ok(found)
    }

    fn sfs_write_permission(&self, path: &Path) -> Result<(), OpError> {
        let evaluator = self.env.gate.evaluator();
        if evaluator.is_state_file(path) || evaluator.is_protected(path) {
            return Err(fail(RESERVED));
        }
        let relative =
            paths::session_relative(path, self.env.session_dir).ok_or_else(|| fail(INVALID))?;
        self.sfs_permit(FileOp::Write, path, &relative)
    }

    fn sfs_rename(&mut self, a: &Value) -> Result<Value, OpError> {
        let source_raw = arg(a, "src")?;
        let dest_raw = arg(a, "dest")?;
        let session = self.env.session_dir;
        let (source, kind) = self.sfs_existing(source_raw)?;
        let dest = self.sfs_locate(dest_raw)?;
        if !movable(session, &source, &dest).map_err(fail)? {
            self.sfs_permit(FileOp::Write, &source.path, source_raw)?;
            return Ok(Value::Null);
        }
        self.sfs_permit(FileOp::Write, &source.path, source_raw)?;
        self.sfs_permit(FileOp::Write, &dest.path, dest_raw)?;
        let approved = self.sfs_tree_permissions(&source, Some(&dest.path))?;
        let guard = |path: &Path| approved.contains(path);
        self.sfs_not_cancelled()?;
        move_entry(session, (source_raw, &source), (dest_raw, &dest), &guard).map_err(fail)?;
        self.sfs_forget_artifacts(&source.path, kind);
        if kind == Kind::File {
            self.sfs_note_artifact(&dest.path);
        } else {
            for old in approved {
                if let Ok(tail) = old.strip_prefix(&source.path) {
                    let moved = dest.path.join(tail);
                    if moved.is_file() {
                        self.sfs_note_artifact(&moved);
                    }
                }
            }
        }
        Ok(Value::Null)
    }

    /// `fs.unlink` (files only) or `fs.rm` (`recursive` for a folder, `force`
    /// to ignore a missing path).
    fn sfs_remove(&mut self, a: &Value, rm: bool) -> Result<Value, OpError> {
        let raw = arg(a, "path")?;
        let recursive = rm && flag(a, "recursive")?;
        let force = rm && flag(a, "force")?;
        let session = self.env.session_dir;
        let spot = match self.sfs_locate(raw) {
            Ok(spot) => spot,
            Err(error) if force => {
                let Ok((base, missing)) = mkdir_plan(session, raw) else {
                    return Err(error);
                };
                if missing.is_empty() {
                    return Err(error);
                }
                let target = missing.iter().fold(base, |path, name| path.join(name));
                self.sfs_write_permission(&target)?;
                return Ok(Value::Null);
            }
            Err(error) => return Err(error),
        };
        let Some(kind) = spot.kind else {
            if force {
                self.sfs_write_permission(&spot.path)?;
                return Ok(Value::Null);
            }
            self.sfs_permit(FileOp::Read, &spot.path, raw)?;
            return Err(fail(MISSING));
        };
        if is_root(session, &spot.path) {
            return Err(fail(ROOT));
        }
        if kind == Kind::Folder {
            if !rm {
                return Err(fail(UNLINK_FOLDER));
            }
            if !recursive {
                return Err(fail(NEEDS_RECURSIVE));
            }
        }
        self.sfs_permit(FileOp::Write, &spot.path, raw)?;
        let approved = self.sfs_tree_permissions(&spot, None)?;
        let guard = |path: &Path| approved.contains(path);
        self.sfs_not_cancelled()?;
        let result = remove(session, raw, &spot, &guard);
        // Whatever is gone is no deliverable of this run any more, also
        // after a removal that stopped halfway.
        let forgotten = self.sfs_forget_artifacts(&spot.path, kind);
        self.artifacts.extend(
            forgotten
                .into_iter()
                .filter(|relative| session.join(relative).exists()),
        );
        result.map_err(fail)?;
        Ok(Value::Null)
    }

    /// Records a file now in `artifacts/` as a deliverable of this run.
    fn sfs_note_artifact(&mut self, path: &Path) {
        if let Some(relative) = paths::session_relative(path, self.env.session_dir) {
            if relative
                .split_once('/')
                .is_some_and(|(dir, _)| dir.eq_ignore_ascii_case("artifacts"))
                && !self.artifacts.contains(&relative)
            {
                self.artifacts.push(relative);
            }
        }
    }

    /// Drops the deliverables at `path` or, for a folder, below it, and
    /// gives them back.
    fn sfs_forget_artifacts(&mut self, path: &Path, kind: Kind) -> Vec<String> {
        let Some(relative) = paths::session_relative(path, self.env.session_dir) else {
            return Vec::new();
        };
        let key = |text: &str| {
            if cfg!(windows) {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let own = key(&relative);
        let prefix = format!("{own}/");
        let (gone, kept) =
            std::mem::take(&mut self.artifacts)
                .into_iter()
                .partition(|artifact: &String| {
                    let artifact = key(artifact);
                    artifact == own || (kind == Kind::Folder && artifact.starts_with(&prefix))
                });
        self.artifacts = kept;
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn session() -> TestDir {
        let dir = TestDir::new();
        for name in ["attachments", "artifacts", "tmp"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        dir
    }

    fn allow_all(_: &Path) -> bool {
        true
    }

    #[test]
    fn locate_tells_files_folders_and_free_names_apart() {
        let dir = session();
        fs::create_dir(dir.path().join("tmp/sub")).unwrap();
        fs::write(dir.path().join("tmp/sub/a.txt"), "abc").unwrap();
        fs::write(dir.path().join("session.json"), "{}").unwrap();
        assert_eq!(
            locate(dir.path(), "tmp/sub/a.txt").unwrap().kind,
            Some(Kind::File)
        );
        assert_eq!(
            locate(dir.path(), "tmp\\sub").unwrap().kind,
            Some(Kind::Folder)
        );
        assert_eq!(locate(dir.path(), "tmp").unwrap().kind, Some(Kind::Folder));
        assert_eq!(locate(dir.path(), "tmp/sub/new.txt").unwrap().kind, None);
        let staging = format!("tmp/download-{}", "a".repeat(32));
        for bad in [
            "",
            "session.json",
            "../session.json",
            "tmp/../session.json",
            "tmp/sub/a.txt:ads",
            "tmp/missing/x.txt",
            "tmp/CON",
            "tmp/x.",
            "tmp/.naru-fs-1.tmp",
            "tmp//a",
            "C:/tmp/a",
            staging.as_str(),
        ] {
            assert!(locate(dir.path(), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn metadata_reports_kind_size_and_time() {
        let dir = session();
        fs::write(dir.path().join("tmp/a.txt"), "hello").unwrap();
        let file = metadata(&locate(dir.path(), "tmp/a.txt").unwrap().path).unwrap();
        assert_eq!(file["kind"], "file");
        assert_eq!(file["size"], 5);
        assert!(file["mtimeMs"].as_f64().unwrap() > 0.0);
        let folder = metadata(&locate(dir.path(), "tmp").unwrap().path).unwrap();
        assert_eq!(folder["kind"], "directory");
    }

    #[test]
    fn roots_are_recognised_and_never_moved() {
        let dir = session();
        fs::create_dir(dir.path().join("tmp/sub")).unwrap();
        let root = locate(dir.path(), "artifacts").unwrap();
        let sub = locate(dir.path(), "tmp/sub").unwrap();
        assert!(is_root(dir.path(), &root.path));
        assert!(!is_root(dir.path(), &sub.path));
        let free = locate(dir.path(), "tmp/x").unwrap();
        assert_eq!(movable(dir.path(), &root, &free), Err(ROOT));
        assert_eq!(movable(dir.path(), &sub, &root), Err(ROOT));
    }

    #[test]
    fn mkdir_plans_and_creates_nested_folders() {
        let dir = session();
        let (base, names) = mkdir_plan(dir.path(), "artifacts/a/b/c").unwrap();
        assert_eq!(names, ["a", "b", "c"]);
        make_dirs(dir.path(), &base, &names).unwrap();
        assert!(dir.path().join("artifacts/a/b/c").is_dir());
        let (_, names) = mkdir_plan(dir.path(), "artifacts/a/b/c").unwrap();
        assert!(names.is_empty());
        fs::write(dir.path().join("tmp/file"), "").unwrap();
        assert_eq!(mkdir_plan(dir.path(), "tmp/file"), Err(EXISTS));
        let staging = format!("tmp/download-{}", "b".repeat(32));
        let deep = format!("tmp/{}", vec!["d"; MAX_DEPTH + 1].join("/"));
        for bad in [
            "tmp/file/x",
            "tmp/a/",
            "tmp/a//b",
            "tmp/nul",
            "tmp/.naru-fs-x",
            "session/x",
            staging.as_str(),
        ] {
            assert!(mkdir_plan(dir.path(), bad).is_err(), "{bad}");
        }
        assert_eq!(mkdir_plan(dir.path(), &deep), Err(TOO_BIG));
    }

    #[test]
    fn remove_takes_a_file_or_a_whole_folder() {
        let dir = session();
        fs::create_dir_all(dir.path().join("tmp/t/u")).unwrap();
        fs::write(dir.path().join("tmp/t/u/x.txt"), "x").unwrap();
        fs::write(dir.path().join("tmp/t/y.txt"), "y").unwrap();
        fs::write(dir.path().join("tmp/z.txt"), "z").unwrap();
        let file = locate(dir.path(), "tmp/z.txt").unwrap();
        remove(dir.path(), "tmp/z.txt", &file, &allow_all).unwrap();
        assert!(!dir.path().join("tmp/z.txt").exists());
        let tree = locate(dir.path(), "tmp/t").unwrap();
        check_tree(dir.path(), &tree.path, &allow_all).unwrap();
        remove(dir.path(), "tmp/t", &tree, &allow_all).unwrap();
        assert!(!dir.path().join("tmp/t").exists());
        assert!(dir.path().join("tmp").is_dir());
        let root = locate(dir.path(), "tmp").unwrap();
        assert_eq!(remove(dir.path(), "tmp", &root, &allow_all), Err(ROOT));
    }

    #[test]
    fn a_guarded_child_stops_the_removal_before_anything_goes() {
        let dir = session();
        fs::create_dir_all(dir.path().join("tmp/t/a")).unwrap();
        fs::write(dir.path().join("tmp/t/a/keep.txt"), "k").unwrap();
        fs::write(dir.path().join("tmp/t/b.txt"), "b").unwrap();
        let guard = |path: &Path| path.file_name().is_none_or(|name| name != "keep.txt");
        let tree = locate(dir.path(), "tmp/t").unwrap();
        assert_eq!(check_tree(dir.path(), &tree.path, &guard), Err(UNSAFE));
        assert_eq!(remove(dir.path(), "tmp/t", &tree, &guard), Err(UNSAFE));
        assert!(dir.path().join("tmp/t/b.txt").exists());
        assert!(dir.path().join("tmp/t/a/keep.txt").exists());
    }

    #[test]
    fn too_deep_a_folder_is_left_whole() {
        let dir = session();
        let mut deep = dir.path().join("tmp/t");
        for _ in 0..=MAX_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        let tree = locate(dir.path(), "tmp/t").unwrap();
        assert_eq!(remove(dir.path(), "tmp/t", &tree, &allow_all), Err(TOO_BIG));
        assert!(deep.is_dir());
    }

    #[test]
    fn scratch_files_inside_a_folder_stop_the_removal() {
        let dir = session();
        fs::create_dir(dir.path().join("tmp/t")).unwrap();
        fs::write(dir.path().join("tmp/t/.naru-fs-1.tmp"), "").unwrap();
        let tree = locate(dir.path(), "tmp/t").unwrap();
        assert_eq!(remove(dir.path(), "tmp/t", &tree, &allow_all), Err(UNSAFE));
        assert!(dir.path().join("tmp/t/.naru-fs-1.tmp").exists());
    }

    #[test]
    fn a_changed_path_is_not_removed() {
        let dir = session();
        fs::write(dir.path().join("tmp/a.txt"), "a").unwrap();
        let spot = locate(dir.path(), "tmp/a.txt").unwrap();
        fs::remove_file(dir.path().join("tmp/a.txt")).unwrap();
        fs::create_dir(dir.path().join("tmp/a.txt")).unwrap();
        assert_eq!(
            remove(dir.path(), "tmp/a.txt", &spot, &allow_all),
            Err(CHANGED)
        );
        assert!(dir.path().join("tmp/a.txt").is_dir());
    }

    #[test]
    fn rename_moves_files_and_folders_and_replaces_only_files() {
        let dir = session();
        fs::write(dir.path().join("tmp/a.txt"), "a").unwrap();
        fs::write(dir.path().join("artifacts/b.txt"), "b").unwrap();
        fs::create_dir_all(dir.path().join("tmp/f/g")).unwrap();
        fs::write(dir.path().join("tmp/f/g/h.txt"), "h").unwrap();

        let source = locate(dir.path(), "tmp/a.txt").unwrap();
        let dest = locate(dir.path(), "artifacts/b.txt").unwrap();
        move_entry(
            dir.path(),
            ("tmp/a.txt", &source),
            ("artifacts/b.txt", &dest),
            &allow_all,
        )
        .unwrap();
        assert!(!dir.path().join("tmp/a.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("artifacts/b.txt")).unwrap(),
            "a"
        );

        let folder = locate(dir.path(), "tmp/f").unwrap();
        let inside = locate(dir.path(), "tmp/f/g/new").unwrap();
        assert_eq!(movable(dir.path(), &folder, &inside), Err(INTO_ITSELF));
        let file = locate(dir.path(), "artifacts/b.txt").unwrap();
        assert_eq!(movable(dir.path(), &folder, &file), Err(KIND_CLASH));
        assert_eq!(movable(dir.path(), &folder, &folder), Ok(false));

        let free = locate(dir.path(), "artifacts/f2").unwrap();
        move_entry(
            dir.path(),
            ("tmp/f", &folder),
            ("artifacts/f2", &free),
            &allow_all,
        )
        .unwrap();
        assert!(dir.path().join("artifacts/f2/g/h.txt").is_file());
        assert!(!dir.path().join("tmp/f").exists());
    }

    #[test]
    fn a_guarded_child_keeps_its_folder_in_place() {
        let dir = session();
        fs::create_dir(dir.path().join("tmp/f")).unwrap();
        fs::write(dir.path().join("tmp/f/keep.txt"), "k").unwrap();
        let guard = |path: &Path| path.file_name().is_none_or(|name| name != "keep.txt");
        let folder = locate(dir.path(), "tmp/f").unwrap();
        let free = locate(dir.path(), "tmp/g").unwrap();
        assert_eq!(
            move_entry(dir.path(), ("tmp/f", &folder), ("tmp/g", &free), &guard),
            Err(UNSAFE)
        );
        assert!(dir.path().join("tmp/f/keep.txt").exists());
    }

    #[test]
    fn arguments_are_checked_for_their_shape() {
        let a = json!({"path": "tmp/a", "recursive": true, "force": "yes", "n": 1});
        assert_eq!(arg(&a, "path").unwrap(), "tmp/a");
        assert!(arg(&a, "n").is_err());
        assert!(arg(&a, "missing").is_err());
        assert!(flag(&a, "recursive").unwrap());
        assert!(!flag(&a, "missing").unwrap());
        assert!(flag(&a, "force").is_err());
        assert_eq!(fail(INVALID).name, "TypeError");
        assert_eq!(fail(MISSING).name, "Error");
    }

    #[cfg(unix)]
    #[test]
    fn links_inside_a_folder_stop_the_removal() {
        let dir = session();
        fs::create_dir(dir.path().join("tmp/t")).unwrap();
        fs::write(dir.path().join("outside.txt"), "o").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.txt"), dir.path().join("tmp/t/l"))
            .unwrap();
        let tree = locate(dir.path(), "tmp/t").unwrap();
        assert_eq!(remove(dir.path(), "tmp/t", &tree, &allow_all), Err(UNSAFE));
        assert!(dir.path().join("outside.txt").exists());
        assert!(locate(dir.path(), "tmp/t/l").is_err());
    }
}
