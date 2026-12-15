//! Making, editing, copying, importing, deleting and switching skills of the
//! user (docs/CEF_R7_SKILLS.md, 4). Every function gets the folder it works
//! in (`skills\user`, or `skills\builtin` for the switch) and never touches a
//! path outside it: a skill is named by its folder name, which must be one
//! plain path component, and a link is refused, not followed.

use super::{
    frontmatter::{self, parse_skill_md},
    fsafe::{self, Kind},
    scan::{scan, Root, Source},
    slug::{name_key, slugify, SlugError},
};
use crate::ai_workspace::replace_file;
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const ALL_REQUIRED: &str = "이름, 설명, 지침을 모두 입력해야 합니다.";
const NAME_LINES: &str = "이름에는 줄바꿈이나 제어 문자를 쓸 수 없습니다.";
const SCHEME: &str =
    "웹사이트 패턴에는 http:// 같은 스킴이나 공백을 쓸 수 없습니다. 예: example.com/path/*";
const SLUG_EMPTY: &str =
    "이름에서 폴더 이름을 만들 수 없습니다. 글자나 숫자가 든 다른 이름을 쓰세요.";
const SLUG_LONG: &str = "이름이 너무 깁니다. 폴더 이름이 100자를 넘을 수 없습니다.";
const SLUG_RESERVED: &str = "이 이름은 Windows가 장치 이름으로 쓰므로 폴더 이름이 될 수 없습니다.";
const INVALID_FRONTMATTER: &str = "SKILL.md의 frontmatter가 올바르지 않습니다.";
const NO_SKILL_MD: &str = "폴더에 SKILL.md가 없습니다.";
const BAD_FOLDER_NAME: &str = "이름이 .으로 시작하거나 node_modules인 폴더는 가져올 수 없습니다.";
const INTO_ITSELF: &str = "사용자 스킬 폴더를 품은 폴더는 가져올 수 없습니다.";
const LINK_REFUSED: &str = "링크(바로가기)인 폴더는 쓸 수 없습니다. 실제 폴더를 고르세요.";
const ONLY_FOLDERS: &str = "폴더 형식의 스킬만 다룰 수 있습니다.";
const NOT_A_FOLDER: &str = "폴더가 아닙니다.";

fn duplicate(name: &str) -> String {
    format!("같은 이름의 사용자 스킬이 이미 있습니다: {name}")
}

fn folder_exists(folder: &str) -> String {
    format!("스킬 폴더가 이미 있습니다: {folder}")
}

fn not_found(folder: &str) -> String {
    format!("스킬을 찾을 수 없습니다: {folder}")
}

const IO_PREFIX: &str = "스킬 파일을 처리하지 못했습니다";

fn io_failure(error: impl std::fmt::Display) -> String {
    format!("{IO_PREFIX}: {error}")
}

/// What the form of a skill holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillDraft {
    pub name: String,
    pub description: String,
    /// Words that call the skill up (`autoInject.keywords`).
    pub keywords: Vec<String>,
    /// Address patterns without a scheme (`autoInject.url`).
    pub websites: Vec<String>,
    pub instructions: String,
    pub enabled: bool,
}

/// The "Keywords" box: one per line or comma separated.
pub fn split_keywords(text: &str) -> Vec<String> {
    text.split(['\n', '\r', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The "Websites" box: one per line.
pub fn split_websites(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A skill that was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub name: String,
    pub folder_name: String,
    /// The `SKILL.md`.
    pub path: PathBuf,
}

/// Fields of the old file that a rewrite keeps.
#[derive(Default)]
struct Preserved {
    icon: Option<String>,
    platform: Option<Vec<String>>,
    agents: Option<Vec<String>>,
    page_scripts: Vec<String>,
}

fn clean(draft: &SkillDraft) -> Result<SkillDraft, String> {
    let name = draft.name.trim().to_owned();
    let description = draft.description.trim().to_owned();
    let instructions = draft.instructions.trim().to_owned();
    if name.is_empty() || description.is_empty() || instructions.is_empty() {
        return Err(ALL_REQUIRED.into());
    }
    if name.chars().any(char::is_control) {
        return Err(NAME_LINES.into());
    }
    let mut seen = HashSet::new();
    let keywords = draft
        .keywords
        .iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty() && seen.insert(k.to_lowercase()))
        .collect();
    let mut websites = Vec::new();
    for site in &draft.websites {
        let site = site.trim();
        if site.is_empty() {
            continue;
        }
        if site.contains("://") || site.contains(char::is_whitespace) {
            return Err(SCHEME.into());
        }
        if !websites.iter().any(|w| w == site) {
            websites.push(site.to_owned());
        }
    }
    Ok(SkillDraft {
        name,
        description,
        keywords,
        websites,
        instructions,
        enabled: draft.enabled,
    })
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn quoted_list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|i| quoted(i)).collect();
    format!("[{}]", parts.join(", "))
}

/// The text of a `SKILL.md`: strings are always double quoted.
fn render(draft: &SkillDraft, keep: &Preserved) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {}\n", quoted(&draft.name)));
    out.push_str(&format!("description: {}\n", quoted(&draft.description)));
    if let Some(icon) = &keep.icon {
        out.push_str(&format!("icon: {}\n", quoted(icon)));
    }
    if let Some(platform) = &keep.platform {
        out.push_str(&format!("platform: {}\n", quoted_list(platform)));
    }
    if let Some(agents) = &keep.agents {
        out.push_str(&format!("agents: {}\n", quoted_list(agents)));
    }
    if !keep.page_scripts.is_empty() {
        out.push_str(&format!(
            "pageScripts: {}\n",
            quoted_list(&keep.page_scripts)
        ));
    }
    if !draft.enabled {
        out.push_str("disabled: true\n");
    }
    if !draft.websites.is_empty() {
        out.push_str("siteSpecific: true\n");
    }
    if !draft.keywords.is_empty() || !draft.websites.is_empty() {
        out.push_str("autoInject:\n");
        if !draft.keywords.is_empty() {
            out.push_str(&format!("  keywords: {}\n", quoted_list(&draft.keywords)));
        }
        if !draft.websites.is_empty() {
            out.push_str(&format!("  url: {}\n", quoted_list(&draft.websites)));
        }
    }
    out.push_str("---\n\n");
    out.push_str(&draft.instructions);
    out.push('\n');
    out
}

fn slug_of(name: &str) -> Result<String, String> {
    slugify(name).map_err(|error| {
        match error {
            SlugError::Empty => SLUG_EMPTY,
            SlugError::TooLong => SLUG_LONG,
            SlugError::Reserved => SLUG_RESERVED,
        }
        .to_owned()
    })
}

/// Whether a skill of the user's with this name is there already, other than
/// the folder `except`.
fn name_taken(user_dir: &Path, name: &str, except: Option<&str>) -> bool {
    let roots = [Root {
        path: user_dir.to_owned(),
        source: Source::User,
    }];
    let key = name_key(name);
    scan(&roots, &HashSet::new()).iter().any(|skill| {
        name_key(&skill.name) == key
            && !except.is_some_and(|folder| skill.folder_name.eq_ignore_ascii_case(folder))
    })
}

/// Makes the folder of a new skill. `fill` puts its files in; when it fails
/// the folder, which this call made, is removed again.
fn make_folder(
    user_dir: &Path,
    folder: &str,
    fill: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(user_dir).map_err(io_failure)?;
    if fsafe::kind(user_dir).map_err(io_failure)? != Kind::Dir {
        return Err(LINK_REFUSED.into());
    }
    let path = user_dir.join(folder);
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(folder_exists(folder));
        }
        Err(error) => return Err(io_failure(error)),
    }
    match fill(&path) {
        Ok(()) => Ok(path),
        Err(error) => {
            let _ = fsafe::remove_tree(&path, 0);
            Err(error)
        }
    }
}

fn write_new(path: &Path, data: impl AsRef<[u8]>) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io_failure)?;
    file.write_all(data.as_ref())
        .and_then(|()| file.sync_all())
        .map_err(io_failure)
}

/// Writes through a temporary file in the same folder, so a reader never
/// sees half a file.
pub(super) fn write_replacing(path: &Path, data: impl AsRef<[u8]>) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| io_failure("no folder"))?;
    let temp = parent.join(format!(".skill-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result =
        write_new(&temp, data).and_then(|()| replace_file(&temp, path).map_err(io_failure));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Makes a skill of the user's own in `user_dir` (`skills\user`).
pub fn create_user_skill(user_dir: &Path, draft: &SkillDraft) -> Result<Saved, String> {
    write_user_skill(user_dir, &clean(draft)?)
}

/// Writes a skill from a draft that is taken as it is (the form has cleaned
/// it, or it comes from the old store).
pub(super) fn write_user_skill(user_dir: &Path, draft: &SkillDraft) -> Result<Saved, String> {
    let folder = slug_of(&draft.name)?;
    if name_taken(user_dir, &draft.name, None) {
        return Err(duplicate(&draft.name));
    }
    let text = render(draft, &Preserved::default());
    let path = make_folder(user_dir, &folder, |dir| {
        write_new(&dir.join("SKILL.md"), &text)
    })?;
    Ok(Saved {
        name: draft.name.clone(),
        path: path.join("SKILL.md"),
        folder_name: folder,
    })
}

/// Whether a refusal was a failure of the disk, which may pass, and not of
/// the data.
pub(super) fn is_io_failure(message: &str) -> bool {
    message.starts_with(IO_PREFIX)
}

/// A folder directly in `root`, a real one: a plain name, not a hidden one,
/// not a link, not a single file.
fn folder_in(root: &Path, folder: &str) -> Result<PathBuf, String> {
    if !fsafe::plain_component(folder) || folder.starts_with('.') {
        return Err(not_found(folder));
    }
    if fsafe::kind(root).map_err(io_failure)? != Kind::Dir {
        return Err(not_found(folder));
    }
    let path = root.join(folder);
    match fsafe::kind(&path).map_err(io_failure)? {
        Kind::Dir => Ok(path),
        Kind::Missing => {
            // A single file `<folder>.md` is a skill but not a folder one.
            if fsafe::kind(&root.join(format!("{folder}.md"))).is_ok_and(|k| k == Kind::File) {
                Err(ONLY_FOLDERS.into())
            } else {
                Err(not_found(folder))
            }
        }
        Kind::Link => Err(LINK_REFUSED.into()),
        Kind::File | Kind::Other => Err(ONLY_FOLDERS.into()),
    }
}

fn read_parsed(folder: &Path) -> Result<(String, frontmatter::Parsed), String> {
    let bytes = fsafe::read_limited(&folder.join("SKILL.md"), fsafe::MAX_SKILL_FILE_BYTES)
        .map_err(|_| NO_SKILL_MD.to_owned())?
        .ok_or_else(|| INVALID_FRONTMATTER.to_owned())?;
    let text = String::from_utf8(bytes).map_err(|_| INVALID_FRONTMATTER.to_owned())?;
    let parsed = parse_skill_md(&text).ok_or_else(|| INVALID_FRONTMATTER.to_owned())?;
    Ok((text, parsed))
}

/// Rewrites the `SKILL.md` of a skill in `user_dir`. The folder keeps its
/// name and preserves the icon, platform, agents and declared page readers.
pub fn edit_user_skill(user_dir: &Path, folder: &str, draft: &SkillDraft) -> Result<Saved, String> {
    let dir = folder_in(user_dir, folder)?;
    let (_, old) = read_parsed(&dir)?;
    let draft = clean(draft)?;
    if name_taken(user_dir, &draft.name, Some(folder)) {
        return Err(duplicate(&draft.name));
    }
    let keep = Preserved {
        icon: old.meta.icon,
        platform: old.meta.platform,
        agents: old.meta.agents,
        page_scripts: old.meta.page_scripts,
    };
    let path = dir.join("SKILL.md");
    write_replacing(&path, render(&draft, &keep))?;
    Ok(Saved {
        name: draft.name,
        folder_name: folder.to_owned(),
        path,
    })
}

fn copy_into(from: &Path, to: &Path) -> Result<(), String> {
    fsafe::copy_contents(from, to, 0, &mut fsafe::CopyBudget::default()).map_err(io_failure)
}

/// Copies a built-in skill, the whole folder, into `user_dir` to be changed.
/// The copy has the same name, so it takes the place of the built-in one.
pub fn duplicate_builtin(
    builtin_dir: &Path,
    user_dir: &Path,
    folder: &str,
) -> Result<Saved, String> {
    let source = folder_in(builtin_dir, folder)?;
    let (_, parsed) = read_parsed(&source)?;
    let name = if parsed.meta.name.is_empty() {
        folder.to_owned()
    } else {
        parsed.meta.name
    };
    let target = slug_of(&name)?;
    if name_taken(user_dir, &name, None) {
        return Err(duplicate(&name));
    }
    let path = make_folder(user_dir, &target, |dir| copy_into(&source, dir))?;
    Ok(Saved {
        name,
        path: path.join("SKILL.md"),
        folder_name: target,
    })
}

/// Copies a folder the user picked into `user_dir`, with its files. The
/// switch stays as the file has it. Links in it are left behind.
pub fn import_folder(source: &Path, user_dir: &Path) -> Result<Saved, String> {
    match fsafe::kind(source).map_err(io_failure)? {
        Kind::Dir => {}
        Kind::Link => return Err(LINK_REFUSED.into()),
        _ => return Err(NOT_A_FOLDER.into()),
    }
    let folder = source
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| fsafe::plain_component(n))
        .ok_or_else(|| NOT_A_FOLDER.to_owned())?
        .to_owned();
    if folder.starts_with('.') || folder.eq_ignore_ascii_case("node_modules") {
        return Err(BAD_FOLDER_NAME.into());
    }
    if fsafe::kind(&source.join("SKILL.md")).map_err(io_failure)? != Kind::File {
        return Err(NO_SKILL_MD.into());
    }
    let (_, parsed) = read_parsed(source)?;
    fs::create_dir_all(user_dir).map_err(io_failure)?;
    let inside = match (fs::canonicalize(source), fs::canonicalize(user_dir)) {
        (Ok(source), Ok(user)) => user.starts_with(&source),
        _ => true,
    };
    if inside {
        return Err(INTO_ITSELF.into());
    }
    let name = if parsed.meta.name.is_empty() {
        folder.clone()
    } else {
        parsed.meta.name
    };
    if name_taken(user_dir, &name, None) {
        return Err(duplicate(&name));
    }
    let path = make_folder(user_dir, &folder, |dir| copy_into(source, dir))?;
    Ok(Saved {
        name,
        path: path.join("SKILL.md"),
        folder_name: folder,
    })
}

/// Deletes a skill of the user's, the whole folder, after checking that it is
/// a real folder directly in `user_dir`.
pub fn delete_user_skill(user_dir: &Path, folder: &str) -> Result<(), String> {
    let dir = folder_in(user_dir, folder)?;
    // The path must be exactly `<user_dir>\<one component>`.
    if dir.parent() != Some(user_dir) {
        return Err(not_found(folder));
    }
    fsafe::remove_tree(&dir, 0).map_err(io_failure)
}

/// Switches a skill of `root` (`skills\user` or `skills\builtin`) on or off by
/// changing the `disabled` line of its `SKILL.md`; no other line is touched.
/// Returns whether the file changed.
pub fn set_enabled(root: &Path, folder: &str, enabled: bool) -> Result<bool, String> {
    let dir = folder_in(root, folder)?;
    let (text, parsed) = read_parsed(&dir)?;
    if parsed.meta.disabled == !enabled {
        return Ok(false);
    }
    let parts = frontmatter::split(&text).ok_or_else(|| INVALID_FRONTMATTER.to_owned())?;
    let (start, end) = parts.yaml_range;
    let eol = if text[..end].contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    // The `disabled` line of the top level, with its line break.
    let mut line_span = None;
    let mut at = start;
    for line in text[start..end].split_inclusive('\n') {
        if line.starts_with("disabled:") {
            line_span = Some((at, at + line.len()));
        }
        at += line.len();
    }
    let mut out = String::with_capacity(text.len() + 20);
    match (enabled, line_span) {
        (true, Some((from, to))) => {
            out.push_str(&text[..from]);
            out.push_str(&text[to..]);
        }
        (false, Some((from, to))) => {
            let ending = &text[from..to][text[from..to].trim_end_matches(['\r', '\n']).len()..];
            out.push_str(&text[..from]);
            out.push_str("disabled: true");
            out.push_str(ending);
            out.push_str(&text[to..]);
        }
        (false, None) => {
            out.push_str(&text[..end]);
            out.push_str("disabled: true");
            out.push_str(eol);
            out.push_str(&text[end..]);
        }
        // Switched on already: nothing to take away.
        (true, None) => return Ok(false),
    }
    write_replacing(&dir.join("SKILL.md"), &out)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_rt::test_support::TestDir, skill_store::testing::*};

    fn draft(name: &str) -> SkillDraft {
        SkillDraft {
            name: name.into(),
            description: "When to use it".into(),
            instructions: "Step one.\nStep two.".into(),
            enabled: true,
            ..SkillDraft::default()
        }
    }

    fn load(user: &Path) -> Vec<crate::skill_store::Skill> {
        scan(
            &[Root {
                path: user.to_owned(),
                source: Source::User,
            }],
            &HashSet::new(),
        )
    }

    #[test]
    fn create_writes_the_file() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        let mut d = draft("주간 지표 검토");
        d.keywords = split_keywords("weekly, 지표\n review ,weekly");
        d.websites = split_websites("github.com/*/issues\n\n example.com ");
        d.enabled = false;
        let saved = create_user_skill(&user, &d).unwrap();
        assert_eq!(saved.folder_name, "주간-지표-검토");
        let text = fs::read_to_string(&saved.path).unwrap();
        assert_eq!(
            text,
            "---\nname: \"주간 지표 검토\"\ndescription: \"When to use it\"\ndisabled: true\n\
             siteSpecific: true\nautoInject:\n  keywords: [\"weekly\", \"지표\", \"review\"]\n  \
             url: [\"github.com/*/issues\", \"example.com\"]\n---\n\nStep one.\nStep two.\n"
        );
        let list = load(&user);
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert!(!s.enabled && s.site_specific);
        assert_eq!(s.keywords, ["weekly", "지표", "review"]);
        assert_eq!(s.urls, ["github.com/*/issues", "example.com"]);
    }

    #[test]
    fn create_quotes_awkward_text() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        let mut d = draft("Say \"hi\": now");
        d.description = "a \\ b # c".into();
        create_user_skill(&user, &d).unwrap();
        let list = load(&user);
        assert_eq!(list[0].name, "Say \"hi\": now");
        assert_eq!(list[0].description, "a \\ b # c");
    }

    #[test]
    fn create_refusals() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        let mut blank = draft("x");
        blank.instructions = "  ".into();
        assert_eq!(create_user_skill(&user, &blank).unwrap_err(), ALL_REQUIRED);
        assert_eq!(
            create_user_skill(&user, &draft("")).unwrap_err(),
            ALL_REQUIRED
        );
        for bad in ["https://a.com", "a.com/x y", "a://b"] {
            let mut d = draft("x");
            d.websites = vec![bad.into()];
            assert_eq!(create_user_skill(&user, &d).unwrap_err(), SCHEME);
        }
        for bad in ["!!!", "node_modules", "  "] {
            assert!(create_user_skill(&user, &draft(bad)).is_err(), "{bad}");
        }
        assert_eq!(
            create_user_skill(&user, &draft("nul")).unwrap_err(),
            SLUG_RESERVED
        );
        assert_eq!(
            create_user_skill(&user, &draft("a\nb")).unwrap_err(),
            NAME_LINES
        );
        assert!(!user.join("x").exists(), "nothing was left behind");

        create_user_skill(&user, &draft("Review")).unwrap();
        assert_eq!(
            create_user_skill(&user, &draft("review ")).unwrap_err(),
            "같은 이름의 사용자 스킬이 이미 있습니다: review"
        );
        // A folder of that name that is not a skill of the same name.
        fs::create_dir_all(user.join("other-name")).unwrap();
        assert_eq!(
            create_user_skill(&user, &draft("Other Name")).unwrap_err(),
            "스킬 폴더가 이미 있습니다: other-name"
        );
    }

    #[test]
    fn edit_keeps_the_old_fields_and_files() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        put(
            &user.join("mine").join("SKILL.md"),
            "---\nname: Mine\ndescription: old\nicon: \"https://e.com/i.png\"\nplatform: [windows]\n\
             agents: aside\npageScripts: [table-data]\nlicense: MIT\n---\nold body\n",
        );
        put(&user.join("mine").join("scripts").join("run.ps1"), "echo");
        let mut d = draft("Mine renamed");
        d.keywords = vec!["k".into()];
        let saved = edit_user_skill(&user, "mine", &d).unwrap();
        assert_eq!(saved.folder_name, "mine");
        let text = fs::read_to_string(&saved.path).unwrap();
        assert!(text.contains(
            "icon: \"https://e.com/i.png\"\nplatform: [\"windows\"]\nagents: [\"aside\"]\n"
        ));
        assert_eq!(
            parse_skill_md(&text).unwrap().meta.page_scripts,
            ["table-data"]
        );
        assert!(!text.contains("license") && text.ends_with("Step two.\n"));
        assert!(user.join("mine").join("scripts").join("run.ps1").exists());
        assert!(!fs::read_dir(user.join("mine")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        // The name of another skill is refused; its own name is not.
        create_user_skill(&user, &draft("Second")).unwrap();
        assert!(edit_user_skill(&user, "mine", &draft("second")).is_err());
        assert!(edit_user_skill(&user, "mine", &draft("MINE RENAMED")).is_ok());
        // A broken file, a missing folder and a bad name.
        put(&user.join("bad").join("SKILL.md"), "no frontmatter");
        assert_eq!(
            edit_user_skill(&user, "bad", &d).unwrap_err(),
            INVALID_FRONTMATTER
        );
        assert!(edit_user_skill(&user, "nope", &d).is_err());
        assert!(edit_user_skill(&user, "..", &d).is_err());
        assert!(edit_user_skill(&user, "mine\\..\\second", &d).is_err());
    }

    #[test]
    fn duplicate_copies_the_folder() {
        let dir = TestDir::new();
        let builtin = dir.path().join("builtin");
        let user = dir.path().join("user");
        put(
            &builtin.join("helper").join("SKILL.md"),
            "---\nname: Helper\ndescription: built in\n---\nBody\n",
        );
        put(
            &builtin.join("helper").join("references").join("r.md"),
            "ref",
        );
        put(&builtin.join("helper").join("scripts").join("s.ps1"), "run");
        let saved = duplicate_builtin(&builtin, &user, "helper").unwrap();
        assert_eq!(saved.folder_name, "helper");
        assert_eq!(
            fs::read_to_string(user.join("helper").join("references").join("r.md")).unwrap(),
            "ref"
        );
        assert!(user.join("helper").join("scripts").join("s.ps1").exists());
        // The copy hides the built-in one.
        let both = scan(
            &[
                Root {
                    path: builtin.clone(),
                    source: Source::Builtin,
                },
                Root {
                    path: user.clone(),
                    source: Source::User,
                },
            ],
            &HashSet::new(),
        );
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].source, Source::User);
        assert_eq!(both[0].overrides, Some(Source::Builtin));
        // A second copy conflicts.
        assert!(duplicate_builtin(&builtin, &user, "helper")
            .unwrap_err()
            .contains("이미 있습니다"));
        assert!(duplicate_builtin(&builtin, &user, "missing").is_err());
    }

    #[test]
    fn import_refusals_and_copy() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        let pick = dir.path().join("pick");
        // No SKILL.md, a bad frontmatter.
        fs::create_dir_all(pick.join("empty")).unwrap();
        assert_eq!(
            import_folder(&pick.join("empty"), &user).unwrap_err(),
            NO_SKILL_MD
        );
        put(&pick.join("badfm").join("SKILL.md"), "---\nname: x\n---\n");
        assert_eq!(
            import_folder(&pick.join("badfm"), &user).unwrap_err(),
            INVALID_FRONTMATTER
        );
        // Names that are not allowed.
        for name in [".hidden", "node_modules"] {
            put(
                &pick.join(name).join("SKILL.md"),
                "---\ndescription: d\n---\n",
            );
            assert_eq!(
                import_folder(&pick.join(name), &user).unwrap_err(),
                BAD_FOLDER_NAME
            );
        }
        // Into itself: the user folder lies inside the picked folder.
        put(
            &dir.path().join("acct").join("SKILL.md"),
            "---\ndescription: d\n---\n",
        );
        let inner = dir.path().join("acct").join("skills").join("user");
        assert_eq!(
            import_folder(&dir.path().join("acct"), &inner).unwrap_err(),
            INTO_ITSELF
        );
        // A file is not a folder.
        assert_eq!(
            import_folder(&pick.join("empty").join("none"), &user).unwrap_err(),
            NOT_A_FOLDER
        );

        // The copy: files, the switch as the file has it, a link left behind.
        put(
            &pick.join("tool").join("SKILL.md"),
            "---\nname: Imported tool\ndescription: d\ndisabled: true\n---\nBody\n",
        );
        put(&pick.join("tool").join("assets").join("a.txt"), "asset");
        let outside = dir.path().join("outside");
        put(&outside.join("secret.txt"), "secret");
        let linked = make_junction(&pick.join("tool").join("link"), &outside);
        let saved = import_folder(&pick.join("tool"), &user).unwrap();
        assert_eq!(saved.name, "Imported tool");
        assert_eq!(
            fs::read_to_string(user.join("tool").join("assets").join("a.txt")).unwrap(),
            "asset"
        );
        assert!(!user.join("tool").join("link").exists());
        assert!(!load(&user)[0].enabled);
        if linked {
            assert!(outside.join("secret.txt").exists());
        }
        // The same folder name conflicts, and so does the same skill name.
        assert!(import_folder(&pick.join("tool"), &user).is_err());
        put(
            &pick.join("tool2").join("SKILL.md"),
            "---\nname: imported TOOL\ndescription: d\n---\n",
        );
        assert!(import_folder(&pick.join("tool2"), &user)
            .unwrap_err()
            .contains("이미 있습니다"));
    }

    #[test]
    fn a_picked_link_is_refused() {
        let dir = TestDir::new();
        let real = dir.path().join("real");
        put(&real.join("SKILL.md"), "---\ndescription: d\n---\n");
        if make_junction(&dir.path().join("viajunction"), &real) {
            assert_eq!(
                import_folder(&dir.path().join("viajunction"), &dir.path().join("user"))
                    .unwrap_err(),
                LINK_REFUSED
            );
        }
    }

    #[test]
    fn delete_checks_the_path() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        put(
            &user.join("gone").join("SKILL.md"),
            "---\ndescription: d\n---\n",
        );
        put(&user.join("gone").join("deep").join("f.txt"), "x");
        put(
            &user.join("keep").join("SKILL.md"),
            "---\ndescription: d\n---\n",
        );
        put(&user.join("single.md"), "---\ndescription: d\n---\n");
        let outside = dir.path().join("outside");
        put(&outside.join("important.txt"), "keep me");
        for bad in [
            "..",
            ".",
            "",
            "a/b",
            "keep\\..",
            "C:\\Windows",
            "..\\outside",
            ".hidden",
            "missing",
        ] {
            assert!(delete_user_skill(&user, bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            delete_user_skill(&user, "single").unwrap_err(),
            ONLY_FOLDERS
        );
        assert!(outside.exists() && user.join("keep").exists());
        // A link inside the folder goes, what it points at stays.
        let linked = make_junction(&user.join("gone").join("deep").join("lnk"), &outside);
        delete_user_skill(&user, "gone").unwrap();
        assert!(!user.join("gone").exists() && user.join("keep").exists());
        assert!(outside.join("important.txt").exists(), "linked={linked}");
        // A link as the skill folder itself is refused.
        if make_junction(&user.join("viajunction"), &outside) {
            assert_eq!(
                delete_user_skill(&user, "viajunction").unwrap_err(),
                LINK_REFUSED
            );
            assert!(outside.join("important.txt").exists());
        }
    }

    #[test]
    fn switching_changes_one_line() {
        let dir = TestDir::new();
        let root = dir.path().join("builtin");
        let original = "---\r\nname: A\r\ndescription: \"keep # this\"\r\n# note\r\nplatform: windows\r\n---\r\nBody\r\ndisabled: true\r\n";
        put(&root.join("a").join("SKILL.md"), original);
        // Already on.
        assert!(!set_enabled(&root, "a", true).unwrap());
        assert!(set_enabled(&root, "a", false).unwrap());
        let off = fs::read_to_string(root.join("a").join("SKILL.md")).unwrap();
        assert_eq!(
            off,
            "---\r\nname: A\r\ndescription: \"keep # this\"\r\n# note\r\nplatform: windows\r\ndisabled: true\r\n---\r\nBody\r\ndisabled: true\r\n"
        );
        assert!(!set_enabled(&root, "a", false).unwrap());
        assert!(set_enabled(&root, "a", true).unwrap());
        assert_eq!(
            fs::read_to_string(root.join("a").join("SKILL.md")).unwrap(),
            original
        );
        // `disabled: false` becomes true in place; then the line goes.
        put(
            &root.join("b").join("SKILL.md"),
            "---\ndescription: d\ndisabled: false\nicon: x\n---\nB\n",
        );
        assert!(set_enabled(&root, "b", false).unwrap());
        assert_eq!(
            fs::read_to_string(root.join("b").join("SKILL.md")).unwrap(),
            "---\ndescription: d\ndisabled: true\nicon: x\n---\nB\n"
        );
        assert!(set_enabled(&root, "b", true).unwrap());
        assert_eq!(
            fs::read_to_string(root.join("b").join("SKILL.md")).unwrap(),
            "---\ndescription: d\nicon: x\n---\nB\n"
        );
        put(&root.join("c").join("SKILL.md"), "broken");
        assert_eq!(
            set_enabled(&root, "c", false).unwrap_err(),
            INVALID_FRONTMATTER
        );
    }
}
