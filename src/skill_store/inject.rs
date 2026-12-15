//! Which skills a message or a page address calls for (docs/CEF_R7_SKILLS.md,
//! 3). This is only the decision, as data: the notice that is shown to the
//! model and the record of what it has read belong to the caller.

use super::{
    scan::Skill,
    slug::{fold_width, name_key},
};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};
use url::Url;

/// Most skills named by one notice.
pub const MAX_INJECTED: usize = 8;
/// Most addresses taken out of one message.
const MAX_URLS_PER_MESSAGE: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectEntry {
    pub name: String,
    pub path: std::path::PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Injection {
    /// Hash of the names in the notice; the caller keeps the ones it has sent.
    pub signature: String,
    pub entries: Vec<InjectEntry>,
}

/// How a path is written in the set of skills already read: lower case, one
/// kind of separator, no `\\?\`.
pub fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
    text.strip_prefix("\\\\?\\").unwrap_or(&text).to_owned()
}

/// The skills to point the model at for a user message (`current_url` is the
/// address of the open tab) or, with an empty message, for a page the agent
/// has just gone to. `None` when there is nothing new to say: every match was
/// read already, or the same set was announced before (`sent`).
pub fn plan_injection(
    skills: &[Skill],
    message: &str,
    current_url: Option<&str>,
    already_read: &HashSet<String>,
    sent: &HashSet<String>,
) -> Option<Injection> {
    let mut urls = urls_in_text(message);
    urls.extend(current_url.and_then(parse_page_url));
    let text = fold_width(message).to_lowercase();

    let mut hits: Vec<(Option<i64>, &Skill)> = Vec::new();
    for skill in skills {
        if !skill.enabled || skill.internal || already_read.contains(&path_key(&skill.path)) {
            continue;
        }
        let score = urls
            .iter()
            .flat_map(|url| skill.urls.iter().filter_map(|p| url_score(p, url)))
            .max();
        let words =
            std::iter::once(skill.name.as_str()).chain(skill.keywords.iter().map(|k| k.as_str()));
        let by_word = !text.is_empty()
            && words.into_iter().any(|word| {
                let word = fold_width(word.trim()).to_lowercase();
                !word.is_empty() && contains_word(&text, &word)
            });
        if score.is_some() || by_word {
            hits.push((score, skill));
        }
    }
    if hits.is_empty() {
        return None;
    }
    // The better address match first, then by name.
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| name_key(&a.1.name).cmp(&name_key(&b.1.name)))
    });
    hits.truncate(MAX_INJECTED);
    let entries: Vec<InjectEntry> = hits
        .into_iter()
        .map(|(_, skill)| InjectEntry {
            name: skill.name.clone(),
            path: skill.path.clone(),
        })
        .collect();
    let signature = signature(entries.iter().map(|e| e.name.as_str()));
    (!sent.contains(&signature)).then_some(Injection { signature, entries })
}

/// The same set of names always has the same signature, in any order.
pub fn signature<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut keys: Vec<String> = names.into_iter().map(name_key).collect();
    keys.sort();
    keys.dedup();
    let digest = Sha256::digest(keys.join("\n").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `word` is in `text` as a word. Both are lower case already. No
/// letter or digit may stand right before it. None may stand right after it
/// either, with one exception: a word that ends in Hangul may be followed by
/// Hangul, because Korean joins particles and endings to the word ("병합" in
/// "병합해 줘", "엑셀" in "엑셀로"). Injection matches the word boundary of
/// English text; this is how it is read for Korean, where the rule as it
/// stands would let a keyword match almost never.
pub fn contains_word(text: &str, word: &str) -> bool {
    let hangul = |c: char| matches!(c, '\u{AC00}'..='\u{D7A3}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}');
    let joins = word.chars().next_back().is_some_and(hangul);
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric)
            && !after.is_some_and(|c| c.is_alphanumeric() && !(joins && hangul(c)))
    })
}

/// The `http(s)` addresses written in a message. An address ends at a space,
/// a quote, an angle bracket or the first character that is not ASCII (so a
/// Korean particle after it is not part of it), without trailing punctuation.
pub fn urls_in_text(text: &str) -> Vec<Url> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while found.len() < MAX_URLS_PER_MESSAGE {
        let Some(at) = ["http://", "https://"]
            .iter()
            .filter_map(|scheme| lower[from..].find(scheme))
            .min()
        else {
            break;
        };
        let start = from + at;
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || !c.is_ascii() || "<>\"'`".contains(c))
            .map_or(text.len(), |n| start + n);
        from = end.max(start + 1);
        let token =
            text[start..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}']);
        if let Ok(url) = Url::parse(token) {
            found.push(url);
        }
    }
    found
}

fn parse_page_url(text: &str) -> Option<Url> {
    Url::parse(text.trim()).ok()
}

/// How well a pattern (`host/path`, no scheme, `*` matches anything) fits an
/// address: host length x 100 + path length x 10 - the number of `*`. A
/// longer, more definite pattern wins. `None` when it does not fit. A pattern
/// with no path fits every path of the host.
pub fn url_score(pattern: &str, url: &Url) -> Option<i64> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let pattern = pattern.trim();
    let (host_part, path_part) = match pattern.split_once('/') {
        Some((host, path)) => (host, path),
        None => (pattern, ""),
    };
    let host_pattern = host_part.trim_end_matches('.').to_lowercase();
    let path_pattern = path_part.trim_start_matches('/');
    if host_pattern.is_empty() || pattern.contains("://") || pattern.contains(char::is_whitespace) {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_lowercase();
    let host_ok = glob(&host_pattern, &host)
        || (host_pattern.contains(':')
            && url
                .port()
                .is_some_and(|port| glob(&host_pattern, &format!("{host}:{port}"))));
    if !host_ok {
        return None;
    }
    if !path_pattern.is_empty() {
        let path = url.path().trim_start_matches('/').trim_end_matches('/');
        if !path_matches(path_pattern.trim_end_matches('/'), path) {
            return None;
        }
    }
    let segments = path_pattern.split('/').filter(|part| *part == "{segment}").count();
    let path_length = path_pattern.chars().count() - segments * ("{segment}".len() - 1);
    let wildcards = host_pattern.matches('*').count() + path_pattern.matches('*').count() + segments;
    Some(
        host_pattern.chars().count() as i64 * 100 + path_length as i64 * 10
            - wildcards as i64,
    )
}

/// Opt-in segment patterns let a site guide distinguish a repository route from a
/// similarly named folder. Older glob patterns keep matching across slashes.
fn path_matches(pattern: &str, path: &str) -> bool {
    let mut parts = pattern.split('/').peekable();
    if !parts.clone().any(|part| part == "{segment}") {
        return glob(pattern, path);
    }
    let mut actual = path.split('/');
    while let Some(part) = parts.next() {
        let Some(value) = actual.next() else { return false };
        if part == "*" && parts.peek().is_none() {
            return true;
        }
        if part == "{segment}" {
            if value.is_empty() {
                return false;
            }
        } else if !glob(part, value) {
            return false;
        }
    }
    actual.next().is_none()
}

/// `*` matches any run of characters (none too); everything else is literal.
fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            backtrack = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star, at)) = backtrack {
            p = star + 1;
            t = at + 1;
            backtrack = Some((star, at + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill_store::scan::Source;
    use std::path::PathBuf;

    fn skill(name: &str, keywords: &[&str], urls: &[&str]) -> Skill {
        Skill {
            name: name.into(),
            description: "d".into(),
            icon: None,
            enabled: true,
            site_specific: false,
            internal: false,
            keywords: keywords.iter().map(|s| s.to_string()).collect(),
            urls: urls.iter().map(|s| s.to_string()).collect(),
            source: Source::User,
            page_scripts: Vec::new(),
            folder: PathBuf::from(format!("C:\\s\\{name}")),
            folder_name: name.into(),
            path: PathBuf::from(format!("C:\\s\\{name}\\SKILL.md")),
            single_file: false,
            overrides: None,
        }
    }

    fn plan(skills: &[Skill], message: &str, url: Option<&str>) -> Vec<String> {
        plan_injection(skills, message, url, &HashSet::new(), &HashSet::new())
            .map(|i| i.entries.into_iter().map(|e| e.name).collect())
            .unwrap_or_default()
    }

    #[test]
    fn keywords_need_a_word_boundary() {
        let skills = [skill("pdf-merge", &["merge pdf", "병합"], &[])];
        assert!(plan(&skills, "Please MERGE PDF files", None).len() == 1);
        assert!(plan(&skills, "use the pdf-merge skill", None).len() == 1);
        assert!(plan(&skills, "remerge pdfs", None).is_empty());
        assert!(plan(&skills, "merge pdfs", None).is_empty());
        // Korean: only a space or punctuation closes a word.
        assert!(plan(&skills, "파일을 병합 해줘", None).len() == 1);
        assert!(plan(&skills, "파일 병합, 부탁", None).len() == 1);
        // A particle or an ending joins a Korean word: it is still the word.
        assert!(plan(&skills, "파일 병합해줘", None).len() == 1);
        assert!(plan(&skills, "병합을 부탁해", None).len() == 1);
        // Nothing may stand before it, and after a word of Latin letters
        // nothing may stand either.
        assert!(plan(&skills, "일병합", None).is_empty());
        assert!(plan(&skills, "merge pdfs now", None).is_empty());
        assert!(plan(&skills, "병합2", None).is_empty());
        // Full-width letters are folded.
        assert!(plan(&[skill("abc", &[], &[])], "ＡＢＣ now", None).len() == 1);
    }

    #[test]
    fn switched_off_and_internal_skills_are_left_out() {
        let mut off = skill("off", &["go"], &[]);
        off.enabled = false;
        let mut internal = skill("inner", &["go"], &[]);
        internal.internal = true;
        assert!(plan(&[off, internal], "go", None).is_empty());
    }

    #[test]
    fn url_patterns_and_scores() {
        let u = |s: &str| Url::parse(s).unwrap();
        let page = u("https://GitHub.com./acme/repo/issues/5?x=1#top");
        assert_eq!(url_score("github.com", &page), Some(1000));
        assert_eq!(
            url_score("github.com/*/repo/issues/*", &page),
            Some(1000 + 15 * 10 - 2)
        );
        assert_eq!(url_score("github.com/acme", &page), None);
        assert_eq!(url_score("*.github.com", &page), None);
        assert_eq!(
            url_score("*.example.com", &u("http://a.example.com/")),
            Some(13 * 100 - 1)
        );
        assert_eq!(
            url_score("example.com/docs", &u("https://example.com/docs/")),
            Some(1100 + 40)
        );
        assert_eq!(
            url_score("example.com:8080", &u("http://example.com:8080/x")),
            Some(1600)
        );
        assert_eq!(
            url_score("example.com", &u("http://example.com:8080/x")),
            Some(1100)
        );
        assert_eq!(url_score("example.com/a", &u("ftp://example.com/a")), None);
        assert_eq!(url_score("https://example.com", &page), None);
        assert_eq!(url_score("", &page), None);
    }

    #[test]
    fn address_in_message_or_tab() {
        let skills = [
            skill("wide", &[], &["example.com"]),
            skill("narrow", &[], &["example.com/shop/*"]),
            skill("other", &[], &["other.org"]),
        ];
        assert_eq!(
            plan(&skills, "open https://example.com/shop/item, then", None),
            ["narrow", "wide"]
        );
        // A Korean particle does not belong to the address.
        assert_eq!(
            plan(&skills, "https://other.org에서 찾아줘", None),
            ["other"]
        );
        assert_eq!(
            plan(&skills, "hello", Some("https://example.com/x")),
            ["wide"]
        );
        // After a navigation, with no message.
        assert_eq!(
            plan(&skills, "", Some("https://example.com/shop/1")),
            ["narrow", "wide"]
        );
        assert!(plan(&skills, "hello", Some("not a url")).is_empty());
    }

    #[test]
    fn signature_and_already_read() {
        let skills = [skill("a", &["go"], &[]), skill("b", &["go"], &[])];
        let first = plan_injection(&skills, "go", None, &HashSet::new(), &HashSet::new()).unwrap();
        assert_eq!(first.signature, signature(["B", "a"]));
        // The same set is not announced twice.
        let sent: HashSet<String> = [first.signature.clone()].into();
        assert!(plan_injection(&skills, "go", None, &HashSet::new(), &sent).is_none());
        // What was read is left out; the smaller set is new.
        let read: HashSet<String> = [path_key(Path::new("c:/S/a/skill.md"))].into();
        let second = plan_injection(&skills, "go", None, &read, &sent).unwrap();
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].name, "b");
        let all: HashSet<String> = [path_key(&skills[0].path), path_key(&skills[1].path)].into();
        assert!(plan_injection(&skills, "go", None, &all, &HashSet::new()).is_none());
    }

    #[test]
    fn a_notice_names_at_most_eight() {
        let many: Vec<Skill> = (0..12)
            .map(|i| skill(&format!("s{i:02}"), &["go"], &[]))
            .collect();
        assert_eq!(plan(&many, "go", None).len(), MAX_INJECTED);
    }
}
