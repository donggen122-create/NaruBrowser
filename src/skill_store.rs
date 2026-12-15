//! The skill store (docs/CEF_R7_SKILLS.md, R7a): skills as folders with a
//! `SKILL.md`, as a library. A skill is a folder (or a `*.md` file in the
//! root) whose frontmatter names it and says when it applies.
//!
//! Nothing here knows the layout of the profile: the callers pass the
//! folders (`skills\user`, `skills\builtin`, a project's `.agents\skills`).
//! Everything on disk is untrusted. Links are never followed, walks have
//! limits (see `fsafe`), a file read is limited to 256 KiB, and a skill is
//! only ever deleted or rewritten directly below the folder it is named in.
//!
//! The old `/name` skills of C12 live on in [`crate::skills`] until R7b
//! replaces them; [`migrate_legacy_skills`] is the one-time move from there.

mod frontmatter;
mod fsafe;
mod inject;
mod manage;
mod migrate;
mod scan;
mod slug;
mod sync;

pub use frontmatter::{parse_skill_md, Frontmatter, Parsed};
pub(crate) use fsafe::is_link;
pub use fsafe::{MAX_SCAN_DEPTH, MAX_SKILLS_PER_ROOT, MAX_SKILL_FILE_BYTES, MAX_WALK_ENTRIES};
pub use inject::{
    contains_word, path_key, plan_injection, signature, url_score, urls_in_text, InjectEntry,
    Injection, MAX_INJECTED,
};
pub use manage::{
    create_user_skill, delete_user_skill, duplicate_builtin, edit_user_skill, import_folder,
    set_enabled, split_keywords, split_websites, Saved, SkillDraft,
};
pub use migrate::{migrate_legacy_skills, Migration};
pub use scan::{
    catalog, changed_ms, scan, CatalogEntry, Root, Skill, SkillCache, Source, CACHE_TTL,
};
pub use slug::{name_key, slugify, SlugError};
pub use sync::{sync_builtin, SyncReport, MANIFEST_NAME};

/// What the tests of the submodules share.
#[cfg(test)]
pub(crate) mod testing {
    use std::{fs, path::Path};

    /// Writes a file, making the folders above it.
    pub fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A directory junction `link` to `target`. False when this machine does
    /// not allow it; the test then skips what needs it.
    pub fn make_junction(link: &Path, target: &Path) -> bool {
        if !cfg!(windows) {
            return false;
        }
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }
}
