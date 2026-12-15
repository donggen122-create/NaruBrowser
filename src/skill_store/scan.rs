//! Finding the skills on disk (docs/CEF_R7_SKILLS.md, 1): a folder with a
//! `SKILL.md`, or a `*.md` file lying in the root. The walk never follows a
//! link, so a cycle cannot happen and a link cannot lead out of a root; it
//! has a depth limit and a count limit.

use super::{
    frontmatter::parse_skill_md,
    fsafe::{self, Kind},
    slug::name_key,
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The only platform Naru runs on.
const PLATFORM: &str = "windows";
/// Names accepted by this browser, including the spelling used by imported skills.
const BROWSER_AGENTS: [&str; 2] = ["naru", "aside"];
/// How long a list is kept.
pub const CACHE_TTL: Duration = Duration::from_secs(5);

/// Where a skill came from. A user skill wins over a built-in one, which wins
/// over any other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Project,
    Builtin,
    User,
}

impl Source {
    fn rank(self) -> u8 {
        match self {
            Source::User => 3,
            Source::Builtin => 2,
            Source::Project => 1,
        }
    }
}

/// A folder to look in: `skills\user`, `skills\builtin` or a project's
/// `.agents\skills`.
#[derive(Clone, Debug)]
pub struct Root {
    pub path: PathBuf,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub enabled: bool,
    pub site_specific: bool,
    pub internal: bool,
    pub keywords: Vec<String>,
    /// `autoInject.url` patterns, without a scheme.
    pub urls: Vec<String>,
    pub page_scripts: Vec<String>,
    pub source: Source,
    /// The skill's folder; for a single-file skill, the root it lies in.
    pub folder: PathBuf,
    /// The folder's name (the file's name without `.md` for a single file).
    pub folder_name: String,
    /// The `SKILL.md` (or the single file).
    pub path: PathBuf,
    pub single_file: bool,
    /// The strongest skill of the same name that this one hides.
    pub overrides: Option<Source>,
}

/// Reads the roots and returns the skills that load here, one per name (the
/// strongest wins), sorted by name. Disabled skills are in the list.
/// `open_gates` are the settings keys that are on: a skill with a
/// `settingsGate` that is not among them does not load.
pub fn scan(roots: &[Root], open_gates: &HashSet<String>) -> Vec<Skill> {
    let mut found = Vec::new();
    for root in roots {
        let mut walk = Walk {
            root,
            open_gates,
            seen: 0,
            count: 0,
            out: &mut found,
        };
        // A root that is a link is not read.
        if matches!(fsafe::kind(&root.path), Ok(Kind::Dir)) {
            walk.visit(&root.path, 0);
        }
    }
    resolve(found)
}

struct Walk<'a> {
    root: &'a Root,
    open_gates: &'a HashSet<String>,
    seen: usize,
    count: usize,
    out: &'a mut Vec<Skill>,
}

impl Walk<'_> {
    fn visit(&mut self, dir: &Path, depth: usize) {
        if self.count >= fsafe::MAX_SKILLS_PER_ROOT {
            return;
        }
        let file = dir.join("SKILL.md");
        if matches!(fsafe::kind(&file), Ok(Kind::File)) {
            // A skill folder is not searched for more skills.
            self.load(dir, &file, false);
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            self.seen += 1;
            if self.seen > fsafe::MAX_WALK_ENTRIES || self.count >= fsafe::MAX_SKILLS_PER_ROOT {
                return;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = entry.path();
            match fsafe::kind(&path) {
                Ok(Kind::Dir) => {
                    if name.starts_with('.')
                        || name.eq_ignore_ascii_case("node_modules")
                        || depth >= fsafe::MAX_SCAN_DEPTH
                    {
                        continue;
                    }
                    self.visit(&path, depth + 1);
                }
                Ok(Kind::File) if depth == 0 && name.to_lowercase().ends_with(".md") => {
                    self.load(dir, &path, true);
                }
                _ => {}
            }
        }
    }

    fn load(&mut self, folder: &Path, file: &Path, single_file: bool) {
        let Ok(Some(bytes)) = fsafe::read_limited(file, fsafe::MAX_SKILL_FILE_BYTES) else {
            return;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return;
        };
        // A file that does not parse is skipped without a word.
        let Some(parsed) = parse_skill_md(&text) else {
            return;
        };
        let meta = parsed.meta;
        if let Some(platforms) = &meta.platform {
            if !platforms.is_empty()
                && !platforms
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(PLATFORM))
            {
                return;
            }
        }
        if let Some(agents) = &meta.agents {
            if !agents.is_empty() && !agents.iter().any(|agent| {
                BROWSER_AGENTS.iter().any(|name| agent.trim().eq_ignore_ascii_case(name))
            }) {
                return;
            }
        }
        if let Some(gate) = &meta.settings_gate {
            if !self.open_gates.contains(gate) {
                return;
            }
        }
        let own_name = if single_file {
            file.file_stem()
        } else {
            folder.file_name()
        };
        let folder_name = own_name
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .to_owned();
        let name = if meta.name.is_empty() {
            folder_name.clone()
        } else {
            meta.name
        };
        self.count += 1;
        self.out.push(Skill {
            name,
            description: meta.description,
            icon: meta.icon,
            enabled: !meta.disabled,
            site_specific: meta.site_specific,
            internal: meta.internal,
            keywords: meta.keywords,
            urls: meta.urls,
            page_scripts: meta.page_scripts,
            source: self.root.source,
            folder: folder.to_owned(),
            folder_name,
            path: file.to_owned(),
            single_file,
            overrides: None,
        });
    }
}

/// One skill per name: user over built-in over the rest, a project before an
/// account folder when the rank is the same.
fn resolve(mut found: Vec<Skill>) -> Vec<Skill> {
    found.sort_by(|a, b| {
        name_key(&a.name)
            .cmp(&name_key(&b.name))
            .then(b.source.rank().cmp(&a.source.rank()))
            .then((a.source != Source::Project).cmp(&(b.source != Source::Project)))
            .then(a.path.cmp(&b.path))
    });
    let mut out: Vec<Skill> = Vec::new();
    for skill in found {
        match out.last_mut() {
            Some(winner) if name_key(&winner.name) == name_key(&skill.name) => {
                if winner.overrides.is_none() {
                    winner.overrides = Some(skill.source);
                }
            }
            _ => out.push(skill),
        }
    }
    out
}

/// The latest modification time of the files of a skill, in Unix
/// milliseconds.
pub fn changed_ms(skill: &Skill) -> Option<u64> {
    if skill.single_file {
        let meta = fs::symlink_metadata(&skill.path).ok()?;
        return fsafe::mtime_ms(&meta);
    }
    fsafe::latest_mtime(&skill.folder)
}

/// A skill as the prompt lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub source: Source,
}

/// The skills that go into the list of the prompt: switched on, not a site
/// guide, not internal, not in `excluded` (names, any case). Data only; the
/// text of the prompt is written by the caller.
pub fn catalog(skills: &[Skill], excluded: &[&str]) -> Vec<CatalogEntry> {
    skills
        .iter()
        .filter(|s| s.enabled && !s.site_specific && !s.internal)
        .filter(|s| {
            !excluded
                .iter()
                .any(|name| name_key(name) == name_key(&s.name))
        })
        .map(|s| CatalogEntry {
            name: s.name.clone(),
            description: s.description.clone(),
            path: s.path.clone(),
            source: s.source,
        })
        .collect()
}

/// The list kept for five seconds. The clock is passed in so that a test need
/// not wait.
#[derive(Default)]
pub struct SkillCache {
    kept: Option<(Instant, Vec<Skill>)>,
}

impl SkillCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The kept list, or what `load` gives when there is none or it is older
    /// than [`CACHE_TTL`].
    pub fn get(&mut self, now: Instant, load: impl FnOnce() -> Vec<Skill>) -> &[Skill] {
        let fresh =
            matches!(&self.kept, Some((at, _)) if now.saturating_duration_since(*at) < CACHE_TTL);
        if !fresh {
            self.kept = Some((now, load()));
        }
        &self.kept.as_ref().map(|(_, list)| list).unwrap()[..]
    }

    /// Every change made through the store calls this.
    pub fn invalidate(&mut self) {
        self.kept = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_rt::test_support::TestDir, skill_store::testing::*};

    fn skill_md(name: &str, extra: &str) -> String {
        format!("---\nname: {name}\ndescription: About {name}\n{extra}---\nDo it.\n")
    }

    fn roots(dir: &Path, source: Source) -> Vec<Root> {
        vec![Root {
            path: dir.to_owned(),
            source,
        }]
    }

    fn names(list: &[Skill]) -> Vec<&str> {
        list.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn finds_folders_single_files_and_skips_names() {
        let dir = TestDir::new();
        let root = dir.path();
        put(&root.join("alpha").join("SKILL.md"), &skill_md("alpha", ""));
        put(&root.join("alpha").join("references").join("a.md"), "no");
        put(
            &root.join("group").join("beta").join("SKILL.md"),
            &skill_md("", ""),
        );
        put(&root.join("single.md"), &skill_md("single", ""));
        put(&root.join("notes.md"), "no frontmatter");
        put(
            &root.join(".hidden").join("SKILL.md"),
            &skill_md("hidden", ""),
        );
        put(
            &root.join("node_modules").join("x").join("SKILL.md"),
            &skill_md("nm", ""),
        );
        put(&root.join("broken").join("SKILL.md"), "---\nname: x\n---\n");
        // Inside a skill folder there is no further search.
        put(
            &root.join("alpha").join("inner").join("SKILL.md"),
            &skill_md("inner", ""),
        );
        let list = scan(&roots(root, Source::User), &HashSet::new());
        assert_eq!(names(&list), ["alpha", "beta", "single"]);
        // The empty name is the folder's name.
        assert_eq!(list[1].folder_name, "beta");
        assert!(list[2].single_file);
        assert_eq!(list[2].folder, root);
    }

    #[test]
    fn depth_and_size_limits() {
        let dir = TestDir::new();
        let root = dir.path();
        let mut deep = root.to_owned();
        for i in 0..=fsafe::MAX_SCAN_DEPTH {
            deep = deep.join(format!("d{i}"));
        }
        put(&deep.join("SKILL.md"), &skill_md("toodeep", ""));
        let mut ok = root.to_owned();
        for i in 0..fsafe::MAX_SCAN_DEPTH {
            ok = ok.join(format!("e{i}"));
        }
        put(&ok.join("SKILL.md"), &skill_md("deepest", ""));
        let big = format!(
            "{}{}",
            skill_md("big", ""),
            "x".repeat(fsafe::MAX_SKILL_FILE_BYTES as usize)
        );
        put(&root.join("big").join("SKILL.md"), &big);
        let list = scan(&roots(root, Source::User), &HashSet::new());
        assert_eq!(names(&list), ["deepest"]);
    }

    #[test]
    fn a_root_holds_at_most_so_many_skills() {
        let dir = TestDir::new();
        for i in 0..fsafe::MAX_SKILLS_PER_ROOT + 5 {
            put(
                &dir.path().join(format!("s{i:04}.md")),
                &skill_md(&format!("s{i:04}"), ""),
            );
        }
        let list = scan(&roots(dir.path(), Source::User), &HashSet::new());
        assert_eq!(list.len(), fsafe::MAX_SKILLS_PER_ROOT);
    }

    #[test]
    fn a_junction_is_not_followed() {
        let dir = TestDir::new();
        let outside = TestDir::new();
        put(&outside.path().join("SKILL.md"), &skill_md("outside", ""));
        let root = dir.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let link = root.join("link");
        if make_junction(&link, outside.path()) {
            put(&root.join("real").join("SKILL.md"), &skill_md("real", ""));
            let list = scan(&roots(&root, Source::User), &HashSet::new());
            assert_eq!(names(&list), ["real"]);
            // The junction goes first, so the outside folder stays whole.
            fs::remove_dir(&link).unwrap();
            assert!(outside.path().join("SKILL.md").exists());
        }
    }

    #[test]
    fn frontmatter_filters() {
        let dir = TestDir::new();
        let root = dir.path();
        put(
            &root.join("a").join("SKILL.md"),
            &skill_md("a", "platform: windows\nagents: [NaRu]\n"),
        );
        put(
            &root.join("b").join("SKILL.md"),
            &skill_md("b", "platform: mac\n"),
        );
        put(
            &root.join("c").join("SKILL.md"),
            &skill_md("c", "platform: [mac, Windows]\n"),
        );
        put(
            &root.join("d").join("SKILL.md"),
            &skill_md("d", "agents: aside-code\n"),
        );
        put(
            &root.join("e").join("SKILL.md"),
            &skill_md("e", "agents: [aside, aside-code]\n"),
        );
        put(
            &root.join("f").join("SKILL.md"),
            &skill_md("f", "settingsGate: lab.x\n"),
        );
        put(
            &root.join("g").join("SKILL.md"),
            &skill_md("g", "disabled: true\n"),
        );
        put(
            &root.join("h").join("SKILL.md"),
            &skill_md("h", "siteSpecific: true\n"),
        );
        put(
            &root.join("i").join("SKILL.md"),
            &skill_md("i", "metadata:\n  internal: true\n"),
        );
        let closed = scan(&roots(root, Source::User), &HashSet::new());
        assert_eq!(names(&closed), ["a", "c", "e", "g", "h", "i"]);
        let open: HashSet<String> = ["lab.x".to_owned()].into();
        let list = scan(&roots(root, Source::User), &open);
        assert_eq!(names(&list), ["a", "c", "e", "f", "g", "h", "i"]);
        // Only the enabled, public ones go to the prompt.
        let shown: Vec<_> = catalog(&list, &["E"]).into_iter().map(|c| c.name).collect();
        assert_eq!(shown, ["a", "c", "f"]);
    }

    #[test]
    fn priority_and_override() {
        let dir = TestDir::new();
        let user = dir.path().join("user");
        let builtin = dir.path().join("builtin");
        let project = dir.path().join("project");
        put(&user.join("x").join("SKILL.md"), &skill_md("Review", ""));
        put(
            &builtin.join("review").join("SKILL.md"),
            &skill_md("review", ""),
        );
        put(
            &project.join("review").join("SKILL.md"),
            &skill_md("REVIEW", ""),
        );
        put(
            &builtin.join("only-builtin").join("SKILL.md"),
            &skill_md("only-builtin", ""),
        );
        put(
            &project.join("only-builtin").join("SKILL.md"),
            &skill_md("only-builtin", ""),
        );
        put(&project.join("p").join("SKILL.md"), &skill_md("p", ""));
        let list = scan(
            &[
                Root {
                    path: project,
                    source: Source::Project,
                },
                Root {
                    path: builtin,
                    source: Source::Builtin,
                },
                Root {
                    path: user.clone(),
                    source: Source::User,
                },
            ],
            &HashSet::new(),
        );
        assert_eq!(names(&list), ["only-builtin", "p", "Review"]);
        assert_eq!(list[2].source, Source::User);
        assert_eq!(list[2].overrides, Some(Source::Builtin));
        assert_eq!(list[0].source, Source::Builtin);
        assert_eq!(list[0].overrides, Some(Source::Project));
        assert_eq!(list[1].overrides, None);
    }

    #[test]
    fn changed_time_is_the_latest_file() {
        let dir = TestDir::new();
        let root = dir.path();
        put(&root.join("a").join("SKILL.md"), &skill_md("a", ""));
        put(&root.join("a").join("scripts").join("run.txt"), "x");
        let list = scan(&roots(root, Source::User), &HashSet::new());
        let a = changed_ms(&list[0]).unwrap();
        let newest =
            fsafe::mtime_ms(&fs::metadata(root.join("a").join("scripts").join("run.txt")).unwrap())
                .unwrap();
        let first =
            fsafe::mtime_ms(&fs::metadata(root.join("a").join("SKILL.md")).unwrap()).unwrap();
        assert_eq!(a, newest.max(first));
    }

    #[test]
    fn cache_lasts_five_seconds_and_can_be_cleared() {
        let mut cache = SkillCache::new();
        let start = Instant::now();
        let mut loads = 0;
        let mut get = |cache: &mut SkillCache, at: Instant| {
            cache.get(at, || {
                loads += 1;
                Vec::new()
            });
        };
        get(&mut cache, start);
        get(&mut cache, start + Duration::from_millis(4_900));
        get(&mut cache, start + Duration::from_millis(5_000));
        cache.invalidate();
        get(&mut cache, start + Duration::from_millis(5_001));
        assert_eq!(loads, 3);
    }
}
