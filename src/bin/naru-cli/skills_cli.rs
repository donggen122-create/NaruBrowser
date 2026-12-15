//! Read-only skill catalog inspection for `naru-cli`.
//!
//! Uses `naru_browser::skill_store` on `<profile>/naru/skills/{builtin,user}`
//! with strict anti-reparse ancestor checks and slug-validated `show <id>`.

use naru_browser::{
    shell_core::DATA_DIR_NAME,
    skill_store::{self, Root, Skill, Source},
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::Path,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::{BAD_ARGS, OUTPUT_ERROR};

const BAD_SKILL_ID: &str = "스킬 ID가 올바르지 않습니다. skills list에서 ID를 확인하세요.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    List,
    Show { raw_id: String, slug: String },
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || matches!(ch.general_category(), GeneralCategory::Format)
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{061C}'
                    | '\u{180E}'
            )
    })
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch.general_category(), GeneralCategory::Format)
                && !matches!(
                    ch,
                    '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{FEFF}'
                        | '\u{061C}'
                        | '\u{180E}'
                )
        })
        .collect()
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["list"] => Ok(Command::List),
        ["show", id] => {
            if id.is_empty()
                || id.starts_with('-')
                || id.contains('/')
                || id.contains('\\')
                || id.contains("..")
                || has_control_or_bidi(id)
            {
                return Err(BAD_SKILL_ID);
            }
            let slug = skill_store::slugify(id).map_err(|_| BAD_SKILL_ID)?;
            Ok(Command::Show {
                raw_id: (*id).to_owned(),
                slug,
            })
        }
        _ => Err(BAD_ARGS),
    }
}

fn source_label(source: Source) -> &'static str {
    match source {
        Source::Builtin => "builtin",
        Source::User => "user",
        Source::Project => "project",
    }
}

fn skill_id(skill: &Skill) -> String {
    skill_store::slugify(&skill.name)
        .or_else(|_| skill_store::slugify(&skill.folder_name))
        .unwrap_or_else(|_| sanitize_text(&skill.folder_name))
}

#[derive(Debug, Serialize)]
struct SkillSummaryDto {
    id: String,
    name: String,
    source: &'static str,
    enabled: bool,
    description: String,
    websites: Vec<String>,
}

#[derive(Debug, Serialize)]
struct SkillDetailDto {
    id: String,
    name: String,
    source: &'static str,
    enabled: bool,
    description: String,
    websites: Vec<String>,
    keywords: Vec<String>,
    site_specific: bool,
    internal: bool,
    single_file: bool,
    overrides: Option<&'static str>,
}

fn is_link_meta(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return true;
        }
    }
    false
}

fn verify_optional_plain_dir(path: &Path, subject: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_link_meta(&meta) || !meta.is_dir() {
                return Err(format!(
                    "{subject} 경로에 링크가 있거나 디렉터리가 아닙니다 ({}).",
                    path.display()
                ));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!(
            "{subject} 메타데이터를 확인하지 못했습니다 ({}). {err}",
            path.display()
        )),
    }
}

fn load_profile_skills(profile: &Path) -> Result<Vec<Skill>, String> {
    if !verify_optional_plain_dir(profile, "프로필 폴더")? {
        return Ok(Vec::new());
    }
    let naru_dir = profile.join(DATA_DIR_NAME);
    if !verify_optional_plain_dir(&naru_dir, "나루 데이터 폴더")? {
        return Ok(Vec::new());
    }
    let skills_dir = naru_dir.join("skills");
    if !verify_optional_plain_dir(&skills_dir, "스킬 폴더")? {
        return Ok(Vec::new());
    }
    let builtin_dir = skills_dir.join("builtin");
    let user_dir = skills_dir.join("user");
    let mut roots = Vec::with_capacity(2);
    if verify_optional_plain_dir(&builtin_dir, "내장 스킬 폴더")? {
        roots.push(Root {
            path: builtin_dir,
            source: Source::Builtin,
        });
    }
    if verify_optional_plain_dir(&user_dir, "사용자 스킬 폴더")? {
        roots.push(Root {
            path: user_dir,
            source: Source::User,
        });
    }
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    Ok(skill_store::scan(&roots, &HashSet::new()))
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    let skills = load_profile_skills(profile)?;
    match command {
        Command::List => {
            let items: Vec<SkillSummaryDto> = skills
                .iter()
                .map(|skill| SkillSummaryDto {
                    id: skill_id(skill),
                    name: sanitize_text(&skill.name),
                    source: source_label(skill.source),
                    enabled: skill.enabled,
                    description: sanitize_text(&skill.description),
                    websites: skill.urls.iter().map(|u| sanitize_text(u)).collect(),
                })
                .collect();
            let write_res = if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "skills": items, "total": items.len() })
                )
            } else if items.is_empty() {
                writeln!(output, "등록된 스킬이 없습니다.")
            } else {
                items.iter().try_for_each(|item| {
                    let state = if item.enabled { "enabled" } else { "disabled" };
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}\t{}",
                        item.id, item.source, state, item.name, item.description
                    )
                })
            };
            write_res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
        Command::Show { raw_id, slug } => {
            let target_key = skill_store::name_key(&raw_id);
            let found = skills.iter().find(|skill| {
                skill_id(skill) == slug
                    || skill_store::name_key(&skill.name) == target_key
                    || skill_store::slugify(&skill.folder_name).ok().as_deref()
                        == Some(slug.as_str())
            });
            let Some(skill) = found else {
                return Err("이 프로필에서 스킬을 찾을 수 없습니다.".to_owned());
            };
            let detail = SkillDetailDto {
                id: skill_id(skill),
                name: sanitize_text(&skill.name),
                source: source_label(skill.source),
                enabled: skill.enabled,
                description: sanitize_text(&skill.description),
                websites: skill.urls.iter().map(|u| sanitize_text(u)).collect(),
                keywords: skill.keywords.iter().map(|k| sanitize_text(k)).collect(),
                site_specific: skill.site_specific,
                internal: skill.internal,
                single_file: skill.single_file,
                overrides: skill.overrides.map(source_label),
            };
            let write_res = if as_json {
                writeln!(output, "{}", json!({ "ok": true, "skill": detail }))
            } else {
                let state = if detail.enabled { "enabled" } else { "disabled" };
                writeln!(
                    output,
                    "ID\t{}\n이름\t{}\n출처\t{}\n상태\t{}\n설명\t{}\n웹사이트\t{}",
                    detail.id,
                    detail.name,
                    detail.source,
                    state,
                    detail.description,
                    if detail.websites.is_empty() {
                        "-".to_owned()
                    } else {
                        detail.websites.join(", ")
                    }
                )
            };
            write_res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use serde_json::Value;
    use std::{ffi::OsString, path::PathBuf};
    use uuid::Uuid;

    struct TempProfile(PathBuf);
    impl TempProfile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-skills-cli-{}", Uuid::new_v4())))
        }
        fn put_skill(&self, source: &str, folder: &str, body: &str) {
            let dir = self
                .0
                .join(DATA_DIR_NAME)
                .join("skills")
                .join(source)
                .join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), body).unwrap();
        }
        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(argv, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }
    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn skills_cli_lists_and_shows_metadata_and_rejects_bad_ids() {
        let profile = TempProfile::new();
        let (code, out, err) = profile.invoke(&["--json", "skills", "list"]);
        assert_eq!(code, 0, "{err}");
        let empty: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(empty["total"], 0);
        assert!(!profile.0.exists());

        profile.put_skill(
            "builtin",
            "summarize",
            "---\nname: Summarize Page\ndescription: Summarize active page\nautoInject:\n  url:\n    - example.com\n---\nBody\n",
        );
        profile.put_skill(
            "user",
            "custom-review",
            "---\nname: Custom Review\ndescription: Review PRs\ndisabled: true\n---\nBody\n",
        );

        let (code, out, err) = profile.invoke(&["--json", "skills", "list"]);
        assert_eq!(code, 0, "{err}");
        let list: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(list["total"], 2);
        let skills = list["skills"].as_array().unwrap();
        assert!(skills
            .iter()
            .any(|s| s["id"] == "summarize-page" && s["source"] == "builtin" && s["enabled"] == true));
        assert!(skills
            .iter()
            .any(|s| s["id"] == "custom-review" && s["source"] == "user" && s["enabled"] == false));

        let (code, out, err) = profile.invoke(&["--json", "skills", "show", "summarize-page"]);
        assert_eq!(code, 0, "{err}");
        let detail: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(detail["skill"]["name"], "Summarize Page");
        assert_eq!(detail["skill"]["websites"], json!(["example.com"]));

        // Missing valid ID -> exit 1
        assert_eq!(profile.invoke(&["skills", "show", "nonexistent"]).0, 1);

        // Bad IDs / traversal / Windows reserved -> exit 2
        for bad in [
            "../escape",
            "a/b",
            r"a\b",
            "CON",
            "node_modules",
            "!!!",
            "-flag",
        ] {
            assert_eq!(profile.invoke(&["skills", "show", bad]).0, 2, "{bad}");
        }
        assert_eq!(profile.invoke(&["skills"]).0, 2);
        assert_eq!(profile.invoke(&["skills", "show"]).0, 2);
    }
}
