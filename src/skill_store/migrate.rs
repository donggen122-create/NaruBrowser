//! The one-time move of the skills of the user from the C12 store
//! (`skills.json`) into `skills\user\<slug>\SKILL.md` (docs/CEF_R7_SKILLS.md,
//! 6). The five built-in skills of C12 are not in that file. Afterwards the
//! file is renamed to `skills.json.migrated` and kept.

use super::{
    fsafe::{self, Kind},
    manage::{is_io_failure, write_user_skill, SkillDraft},
};
use crate::ai_workspace::move_new;
use serde::Deserialize;
use std::path::Path;

/// Far above 100 skills of 6,000 characters (the limit of the old store).
const MAX_LEGACY_BYTES: u64 = 4 * 1024 * 1024;
const MIGRATED_SUFFIX: &str = ".migrated";

/// What the old file holds, as far as the move needs it. Unknown fields are
/// ignored: a later version of the old store must not block the move.
#[derive(Deserialize)]
struct Legacy {
    #[serde(default)]
    items: Vec<LegacyItem>,
}

#[derive(Deserialize)]
struct LegacyItem {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    instructions: String,
    #[serde(default = "on")]
    enabled: bool,
    #[serde(default)]
    origin: String,
}

fn on() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Migration {
    /// Names that were written.
    pub moved: Vec<String>,
    /// Names that were not, with the reason (a name that is taken already,
    /// a name that cannot be a folder, a disk error).
    pub skipped: Vec<(String, String)>,
    /// `skills.json` was renamed to `skills.json.migrated`.
    pub renamed: bool,
}

/// Moves the skills of `legacy_file` (`<profile>\naru\ai\skills.json`) into
/// `user_dir`. A missing file is nothing to do. The file is renamed only when
/// no skill failed for a reason of the disk, so that the next start tries
/// again; a skill that was written already is then found as taken and left
/// as it is. `now_ms` names the file when `.migrated` exists already.
pub fn migrate_legacy_skills(
    legacy_file: &Path,
    user_dir: &Path,
    now_ms: u64,
) -> Result<Migration, String> {
    let mut report = Migration::default();
    match fsafe::kind(legacy_file).map_err(|e| e.to_string())? {
        Kind::Missing => return Ok(report),
        Kind::File => {}
        _ => return Err("skills.json이 파일이 아니어서 옮기지 않았습니다.".into()),
    }
    let bytes = fsafe::read_limited(legacy_file, MAX_LEGACY_BYTES)
        .map_err(|e| format!("skills.json을 읽지 못했습니다: {e}"))?
        .ok_or("skills.json이 너무 커서 옮기지 않았습니다.")?;
    let legacy: Legacy = serde_json::from_slice(&bytes)
        .map_err(|_| "skills.json을 이해하지 못해 옮기지 않았습니다.".to_owned())?;

    let mut disk_failed = false;
    for item in legacy.items {
        let name = item.name.trim().to_owned();
        // The built-in skills are not the user's to move.
        if item.origin == "builtin" {
            continue;
        }
        if item.instructions.trim().is_empty() || name.is_empty() {
            report
                .skipped
                .push((name, "이름이나 지시문이 비어 있습니다.".into()));
            continue;
        }
        let description = match item.description.trim() {
            "" => name.clone(),
            text => text.to_owned(),
        };
        let draft = SkillDraft {
            name: name.clone(),
            description,
            instructions: item.instructions.trim().to_owned(),
            enabled: item.enabled,
            ..SkillDraft::default()
        };
        match write_user_skill(user_dir, &draft) {
            Ok(_) => report.moved.push(name),
            Err(reason) => {
                disk_failed |= is_io_failure(&reason);
                report.skipped.push((name, reason));
            }
        }
    }
    if !disk_failed {
        let name = legacy_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skills.json");
        let mut target = legacy_file.with_file_name(format!("{name}{MIGRATED_SUFFIX}"));
        if fsafe::kind(&target).map_err(|e| e.to_string())? != Kind::Missing {
            target = legacy_file.with_file_name(format!("{name}{MIGRATED_SUFFIX}-{now_ms}"));
        }
        move_new(legacy_file, &target)
            .map_err(|e| format!("skills.json의 이름을 바꾸지 못했습니다: {e}"))?;
        report.renamed = true;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_rt::test_support::TestDir, skill_store::testing::*};
    use std::fs;

    const OLD: &str = r#"{
      "version": 1,
      "disabled_builtins": ["summarize"],
      "items": [
        {"name":"weekly","title":"Weekly","description":"","instructions":"Do the weekly review.\nThen stop.","argument_hint":"week","enabled":true,"origin":"user","created_at_ms":1,"updated_at_ms":2},
        {"name":"quiet","title":"Quiet","description":"Not now","instructions":"Stay quiet.","argument_hint":"","enabled":false,"origin":"import","created_at_ms":1,"updated_at_ms":2},
        {"name":"summarize","title":"S","description":"","instructions":"built in","argument_hint":"","enabled":true,"origin":"builtin","created_at_ms":0,"updated_at_ms":0}
      ]
    }"#;

    #[test]
    fn moves_the_skills_once() {
        let dir = TestDir::new();
        let old = dir.path().join("ai").join("skills.json");
        let user = dir.path().join("ai").join("skills").join("user");
        put(&old, OLD);
        let report = migrate_legacy_skills(&old, &user, 7).unwrap();
        assert_eq!(report.moved, ["weekly", "quiet"]);
        assert!(report.skipped.is_empty() && report.renamed);
        assert_eq!(
            fs::read_to_string(user.join("weekly").join("SKILL.md")).unwrap(),
            "---\nname: \"weekly\"\ndescription: \"weekly\"\n---\n\nDo the weekly review.\nThen stop.\n"
        );
        assert_eq!(
            fs::read_to_string(user.join("quiet").join("SKILL.md")).unwrap(),
            "---\nname: \"quiet\"\ndescription: \"Not now\"\ndisabled: true\n---\n\nStay quiet.\n"
        );
        assert!(!user.join("summarize").exists());
        assert!(!old.exists() && old.with_file_name("skills.json.migrated").exists());
        // Nothing left to do the second time.
        assert_eq!(
            migrate_legacy_skills(&old, &user, 8).unwrap(),
            Migration::default()
        );
    }

    #[test]
    fn taken_names_are_left_and_the_old_file_still_renamed() {
        let dir = TestDir::new();
        let old = dir.path().join("skills.json");
        let user = dir.path().join("user");
        put(&old, OLD);
        put(&old.with_file_name("skills.json.migrated"), "earlier");
        put(
            &user.join("weekly").join("SKILL.md"),
            "---\nname: Weekly\ndescription: mine\n---\nmine\n",
        );
        let report = migrate_legacy_skills(&old, &user, 9).unwrap();
        assert_eq!(report.moved, ["quiet"]);
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].1.contains("이미 있습니다"));
        assert!(fs::read_to_string(user.join("weekly").join("SKILL.md"))
            .unwrap()
            .contains("mine"));
        assert_eq!(
            fs::read_to_string(dir.path().join("skills.json.migrated")).unwrap(),
            "earlier"
        );
        assert!(dir.path().join("skills.json.migrated-9").exists());
    }

    #[test]
    fn an_unreadable_file_stays() {
        let dir = TestDir::new();
        let old = dir.path().join("skills.json");
        put(&old, "{ not json");
        assert!(migrate_legacy_skills(&old, &dir.path().join("user"), 1).is_err());
        assert!(old.exists() && !dir.path().join("user").exists());
        let missing = dir.path().join("none.json");
        assert_eq!(
            migrate_legacy_skills(&missing, &dir.path().join("user"), 1).unwrap(),
            Migration::default()
        );
    }

    #[test]
    fn a_disk_failure_keeps_the_file_for_the_next_start() {
        let dir = TestDir::new();
        let old = dir.path().join("skills.json");
        put(&old, OLD);
        // `user` is a file, so no folder can be made in it.
        let user = dir.path().join("user");
        put(&user, "in the way");
        let report = migrate_legacy_skills(&old, &user, 1).unwrap();
        assert!(report.moved.is_empty() && !report.renamed && old.exists());
        assert_eq!(report.skipped.len(), 2);
    }
}
