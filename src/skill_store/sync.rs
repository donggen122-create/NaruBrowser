//! The start-up copy of the skills that ship with the app into
//! `skills\builtin\` (docs/CEF_R7_SKILLS.md, 2). `.bootstrap-manifest.json`
//! keeps the SHA-256 of every file as it was copied; only what was added,
//! changed or taken away in the bundle is applied, so a switch the user set in
//! a built-in `SKILL.md` stays until that file changes in the bundle.
//!
//! The bundle is read whole and checked before anything is written. A link or
//! a file with more than one name in it stops the sync with nothing changed.

use super::{
    fsafe::{self, Kind},
    manage::write_replacing,
};
use crate::ai_workspace::move_new;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const MANIFEST_NAME: &str = ".bootstrap-manifest.json";
const MANIFEST_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
/// Largest file of the bundle.
pub const MAX_BUNDLE_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub unchanged: usize,
    /// The manifest could not be read and was moved aside (`.corrupt-<ms>`).
    pub manifest_rebuilt: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    files: BTreeMap<String, String>,
}

struct BundleFile {
    rel: String,
    bytes: Vec<u8>,
    hash: String,
}

fn failure(text: impl std::fmt::Display) -> String {
    format!("내장 스킬을 동기화하지 못했습니다: {text}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Copies `bundle` (the folder that ships with the app) into `builtin_dir`.
/// `now_ms` names a manifest that has to be moved aside.
pub fn sync_builtin(bundle: &Path, builtin_dir: &Path, now_ms: u64) -> Result<SyncReport, String> {
    if fsafe::kind(bundle).map_err(failure)? != Kind::Dir {
        // Nothing is removed because the bundle is not there.
        return Err(failure("묶음 폴더를 찾을 수 없습니다."));
    }
    let mut files = Vec::new();
    collect(bundle, "", 0, &mut Totals::default(), &mut files)?;

    fs::create_dir_all(builtin_dir).map_err(failure)?;
    if fsafe::kind(builtin_dir).map_err(failure)? != Kind::Dir {
        return Err(failure("builtin 폴더가 링크이거나 폴더가 아닙니다."));
    }
    let mut report = SyncReport::default();
    let old = read_manifest(builtin_dir, now_ms, &mut report)?;

    for file in &files {
        let dest = builtin_dir.join(file.rel.replace('/', "\\"));
        let known = old.get(&file.rel);
        let on_disk = matches!(fsafe::kind(&dest), Ok(Kind::File));
        if known == Some(&file.hash) && on_disk {
            report.unchanged += 1;
            continue;
        }
        place(builtin_dir, &file.rel, &file.bytes)?;
        if known.is_some() && on_disk {
            report.changed += 1;
        } else {
            report.added += 1;
        }
    }
    let kept: std::collections::HashSet<&str> = files.iter().map(|f| f.rel.as_str()).collect();
    for rel in old.keys().filter(|rel| !kept.contains(rel.as_str())) {
        remove(builtin_dir, rel)?;
        report.removed += 1;
    }

    let manifest = Manifest {
        version: MANIFEST_VERSION,
        files: files
            .iter()
            .map(|f| (f.rel.clone(), f.hash.clone()))
            .collect(),
    };
    let text = serde_json::to_string_pretty(&manifest).map_err(failure)?;
    write_replacing(&builtin_dir.join(MANIFEST_NAME), &text).map_err(failure)?;
    Ok(report)
}

#[derive(Default)]
struct Totals {
    entries: usize,
    bytes: u64,
}

fn collect(
    dir: &Path,
    prefix: &str,
    depth: usize,
    totals: &mut Totals,
    out: &mut Vec<BundleFile>,
) -> Result<(), String> {
    if depth > fsafe::MAX_TREE_DEPTH {
        return Err(failure("묶음 폴더가 너무 깊습니다."));
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(failure)?
        .collect::<Result<_, _>>()
        .map_err(failure)?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        totals.entries += 1;
        if totals.entries > fsafe::MAX_WALK_ENTRIES {
            return Err(failure("묶음 폴더에 항목이 너무 많습니다."));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| failure("묶음에 읽을 수 없는 파일 이름이 있습니다."))?;
        if !fsafe::plain_component(&name) {
            return Err(failure(format!(
                "묶음의 파일 이름이 올바르지 않습니다: {name}"
            )));
        }
        let path = entry.path();
        let rel = format!("{prefix}{name}");
        match fsafe::kind(&path).map_err(failure)? {
            Kind::Dir => collect(&path, &format!("{rel}/"), depth + 1, totals, out)?,
            Kind::File => {
                let file = fsafe::open_regular(&path).map_err(failure)?;
                if fsafe::link_count(&file).map_err(failure)? > 1 {
                    return Err(failure(format!(
                        "묶음의 파일이 여러 이름을 가집니다: {rel}"
                    )));
                }
                drop(file);
                let bytes = fsafe::read_limited(&path, MAX_BUNDLE_FILE_BYTES)
                    .map_err(failure)?
                    .ok_or_else(|| failure(format!("묶음의 파일이 너무 큽니다: {rel}")))?;
                totals.bytes += bytes.len() as u64;
                if totals.bytes > fsafe::MAX_COPY_BYTES {
                    return Err(failure("묶음이 너무 큽니다."));
                }
                let hash = hex(&Sha256::digest(&bytes));
                out.push(BundleFile { rel, bytes, hash });
            }
            Kind::Link => return Err(failure(format!("묶음에 링크가 있습니다: {rel}"))),
            Kind::Other | Kind::Missing => {
                return Err(failure(format!("묶음에 알 수 없는 항목이 있습니다: {rel}")));
            }
        }
    }
    Ok(())
}

/// A manifest is accepted only when every path in it is a plain relative path
/// that cannot leave `builtin\`.
fn valid(manifest: &Manifest) -> bool {
    manifest.version == MANIFEST_VERSION
        && manifest.files.iter().all(|(rel, hash)| {
            !rel.is_empty()
                && rel.split('/').all(fsafe::plain_component)
                && hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn read_manifest(
    builtin_dir: &Path,
    now_ms: u64,
    report: &mut SyncReport,
) -> Result<BTreeMap<String, String>, String> {
    let path = builtin_dir.join(MANIFEST_NAME);
    let parsed = match fsafe::kind(&path).map_err(failure)? {
        Kind::Missing => return Ok(BTreeMap::new()),
        Kind::File => fsafe::read_limited(&path, MAX_MANIFEST_BYTES)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
            .filter(valid),
        _ => None,
    };
    match parsed {
        Some(manifest) => Ok(manifest.files),
        None => {
            let aside = builtin_dir.join(format!("{MANIFEST_NAME}.corrupt-{now_ms}"));
            move_new(&path, &aside).map_err(failure)?;
            report.manifest_rebuilt = true;
            Ok(BTreeMap::new())
        }
    }
}

/// The folders above `rel` inside `builtin_dir`, made when `create` and
/// otherwise looked at; a link on the way is an error.
fn parent_of(builtin_dir: &Path, rel: &str, create: bool) -> Result<Option<PathBuf>, String> {
    let mut path = builtin_dir.to_owned();
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        path.push(part);
        match fsafe::kind(&path).map_err(failure)? {
            Kind::Dir => {}
            Kind::Missing if create => fs::create_dir(&path).map_err(failure)?,
            Kind::Missing => return Ok(None),
            _ => {
                return Err(failure(format!(
                    "builtin 안에 링크나 파일이 있습니다: {rel}"
                )))
            }
        }
    }
    Ok(Some(path))
}

fn place(builtin_dir: &Path, rel: &str, bytes: &[u8]) -> Result<(), String> {
    let parent = parent_of(builtin_dir, rel, true)?.ok_or_else(|| failure(rel))?;
    let dest = parent.join(rel.rsplit('/').next().unwrap_or(rel));
    match fsafe::kind(&dest).map_err(failure)? {
        Kind::Missing => {}
        Kind::File => {
            let file = fsafe::open_regular(&dest).map_err(failure)?;
            if fsafe::link_count(&file).map_err(failure)? > 1 {
                return Err(failure(format!(
                    "여러 이름을 가진 파일은 덮지 않습니다: {rel}"
                )));
            }
        }
        _ => return Err(failure(format!("링크나 폴더는 덮지 않습니다: {rel}"))),
    }
    write_replacing(&dest, bytes)
}

fn remove(builtin_dir: &Path, rel: &str) -> Result<(), String> {
    let Some(parent) = parent_of(builtin_dir, rel, false)? else {
        return Ok(());
    };
    let dest = parent.join(rel.rsplit('/').next().unwrap_or(rel));
    match fsafe::kind(&dest).map_err(failure)? {
        Kind::Missing => {}
        Kind::File => {
            let file = fsafe::open_regular(&dest).map_err(failure)?;
            if fsafe::link_count(&file).map_err(failure)? > 1 {
                return Err(failure(format!(
                    "여러 이름을 가진 파일은 지우지 않습니다: {rel}"
                )));
            }
            drop(file);
            fs::remove_file(&dest).map_err(failure)?;
        }
        _ => return Err(failure(format!("링크나 폴더는 지우지 않습니다: {rel}"))),
    }
    // Folders that are empty now; the first one that is not ends it.
    let mut up = parent;
    while up != builtin_dir && fs::remove_dir(&up).is_ok() {
        if !up.pop() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_rt::test_support::TestDir, skill_store::testing::*};

    fn manifest_files(builtin: &Path) -> BTreeMap<String, String> {
        let text = fs::read_to_string(builtin.join(MANIFEST_NAME)).unwrap();
        serde_json::from_str::<Manifest>(&text).unwrap().files
    }

    fn setup() -> (TestDir, PathBuf, PathBuf) {
        let dir = TestDir::new();
        let bundle = dir.path().join("bundle");
        let builtin = dir.path().join("acct").join("skills").join("builtin");
        put(
            &bundle.join("one").join("SKILL.md"),
            "---\ndescription: one\n---\nA\n",
        );
        put(&bundle.join("one").join("references").join("r.md"), "ref");
        put(
            &bundle.join("two").join("SKILL.md"),
            "---\ndescription: two\n---\nB\n",
        );
        (dir, bundle, builtin)
    }

    #[test]
    fn adds_then_leaves_alone() {
        let (_dir, bundle, builtin) = setup();
        let first = sync_builtin(&bundle, &builtin, 1).unwrap();
        assert_eq!(
            (first.added, first.changed, first.removed, first.unchanged),
            (3, 0, 0, 0)
        );
        assert_eq!(
            fs::read_to_string(builtin.join("one").join("references").join("r.md")).unwrap(),
            "ref"
        );
        let files = manifest_files(&builtin);
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["one/SKILL.md", "one/references/r.md", "two/SKILL.md"]
        );
        assert_eq!(files["two/SKILL.md"].len(), 64);
        let again = sync_builtin(&bundle, &builtin, 2).unwrap();
        assert_eq!(
            (again.added, again.changed, again.removed, again.unchanged),
            (0, 0, 0, 3)
        );
        assert!(!fs::read_dir(&builtin).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("tmp")));
    }

    #[test]
    fn applies_changes_and_removals_only() {
        let (_dir, bundle, builtin) = setup();
        sync_builtin(&bundle, &builtin, 1).unwrap();
        // The user switched a skill off; the bundle did not change it.
        let one = builtin.join("one").join("SKILL.md");
        fs::write(&one, "---\ndescription: one\ndisabled: true\n---\nA\n").unwrap();
        // A file the bundle never had stays.
        put(&builtin.join("mine.txt"), "mine");
        fs::write(
            bundle.join("two").join("SKILL.md"),
            "---\ndescription: two v2\n---\nB\n",
        )
        .unwrap();
        fs::remove_dir_all(bundle.join("one").join("references")).unwrap();
        put(
            &bundle.join("three").join("SKILL.md"),
            "---\ndescription: three\n---\n",
        );
        let report = sync_builtin(&bundle, &builtin, 2).unwrap();
        assert_eq!(
            (
                report.added,
                report.changed,
                report.removed,
                report.unchanged
            ),
            (1, 1, 1, 1)
        );
        assert!(fs::read_to_string(&one).unwrap().contains("disabled: true"));
        assert!(fs::read_to_string(builtin.join("two").join("SKILL.md"))
            .unwrap()
            .contains("v2"));
        assert!(
            !builtin.join("one").join("references").exists(),
            "empty folder removed too"
        );
        assert!(
            builtin.join("three").join("SKILL.md").exists() && builtin.join("mine.txt").exists()
        );
        // A file that was deleted is put back.
        fs::remove_file(builtin.join("two").join("SKILL.md")).unwrap();
        let back = sync_builtin(&bundle, &builtin, 3).unwrap();
        assert_eq!(back.added, 1);
        // A whole skill that leaves the bundle leaves builtin.
        fs::remove_dir_all(bundle.join("three")).unwrap();
        sync_builtin(&bundle, &builtin, 4).unwrap();
        assert!(!builtin.join("three").exists());
    }

    #[test]
    fn a_broken_manifest_is_moved_aside() {
        let (_dir, bundle, builtin) = setup();
        sync_builtin(&bundle, &builtin, 1).unwrap();
        let broken: [&str; 4] = [
            "not json",
            "{\"version\":2,\"files\":{}}",
            "{\"version\":1,\"files\":{\"../evil.txt\":\"0000000000000000000000000000000000000000000000000000000000000000\"}}",
            "{\"version\":1,\"files\":{\"a/SKILL.md\":\"short\"}}",
        ];
        for (n, text) in broken.iter().enumerate() {
            fs::write(builtin.join(MANIFEST_NAME), text).unwrap();
            let report = sync_builtin(&bundle, &builtin, 100 + n as u64).unwrap();
            assert!(report.manifest_rebuilt, "{text}");
            assert_eq!(
                fs::read_to_string(builtin.join(format!("{MANIFEST_NAME}.corrupt-{}", 100 + n)))
                    .unwrap(),
                *text
            );
            assert_eq!(manifest_files(&builtin).len(), 3);
        }
    }

    #[test]
    fn a_missing_bundle_changes_nothing() {
        let (dir, bundle, builtin) = setup();
        sync_builtin(&bundle, &builtin, 1).unwrap();
        assert!(sync_builtin(&dir.path().join("nowhere"), &builtin, 2).is_err());
        assert!(builtin.join("one").join("SKILL.md").exists());
    }

    #[test]
    fn links_are_refused() {
        let (dir, bundle, builtin) = setup();
        let outside = dir.path().join("outside");
        put(&outside.join("x.md"), "outside");
        // A link in the bundle stops the sync before anything is written.
        if make_junction(&bundle.join("evil"), &outside) {
            assert!(sync_builtin(&bundle, &builtin, 1).is_err());
            assert!(!builtin.exists() || !builtin.join("one").exists());
            fs::remove_dir(bundle.join("evil")).unwrap();
        }
        // A link in builtin that a path of the bundle goes through.
        sync_builtin(&bundle, &builtin, 2).unwrap();
        put(
            &bundle.join("evil").join("SKILL.md"),
            "---\ndescription: e\n---\n",
        );
        if make_junction(&builtin.join("evil"), &outside) {
            assert!(sync_builtin(&bundle, &builtin, 3).is_err());
            assert!(!outside.join("SKILL.md").exists());
            assert!(outside.join("x.md").exists());
        }
        // A file with a second name.
        let (dir2, bundle2, builtin2) = setup();
        let twin = dir2.path().join("twin.md");
        put(&twin, "twin");
        if fs::hard_link(&twin, bundle2.join("one").join("twin.md")).is_ok() {
            assert!(sync_builtin(&bundle2, &builtin2, 1).is_err());
            assert!(!builtin2.join("one").exists());
        }
    }

    #[test]
    fn a_removal_does_not_follow_a_link() {
        let (dir, bundle, builtin) = setup();
        sync_builtin(&bundle, &builtin, 1).unwrap();
        let outside = dir.path().join("outside");
        put(&outside.join("references").join("r.md"), "keep");
        // `one\references` becomes a link; the bundle drops that file.
        fs::remove_dir_all(builtin.join("one").join("references")).unwrap();
        if make_junction(
            &builtin.join("one").join("references"),
            &outside.join("references"),
        ) {
            fs::remove_dir_all(bundle.join("one").join("references")).unwrap();
            assert!(sync_builtin(&bundle, &builtin, 2).is_err());
            assert!(outside.join("references").join("r.md").exists());
        }
    }
}
