//! Address-bar suggestions. Pure ranking logic; the host collects the sources.

use std::collections::HashSet;

use serde::Serialize;

use crate::{
    browser_settings,
    model::{classify_input, AddressInput},
};

/// Maximum number of rows, including the default action.
pub const MAX_SUGGESTIONS: usize = 8;
const RECENT_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenTabSource {
    pub id: u64,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkSource {
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySource {
    pub url: String,
    pub title: String,
    pub visit_count: u32,
    /// Milliseconds since the Unix epoch.
    pub last_visit_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedTabSource {
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub tabs: Vec<OpenTabSource>,
    pub bookmarks: Vec<BookmarkSource>,
    pub history: Vec<HistorySource>,
    pub closed: Vec<ClosedTabSource>,
    /// Current time in milliseconds since the Unix epoch (7-day recency rule).
    pub now_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    Navigate,
    Search,
    Tab,
    Bookmark,
    History,
    Closed,
}

/// One row of the suggestion list, shaped for the shell payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    pub title: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

struct Candidate {
    kind: SuggestionKind,
    /// Source order for tie-breaks and de-duplication: lower wins.
    order: u8,
    title: String,
    url: String,
    tab_id: Option<u64>,
    weight: u64,
}

/// Compute the suggestion rows for the current input using only built-in engines
/// and built-in bang shortcuts.
///
/// `engine` is the id of the default search engine; an unknown id falls back
/// to the default engine when building the search row's URL.
pub fn suggest(input: &str, sources: &Sources, engine: &str) -> Vec<Suggestion> {
    suggest_with_custom_engines(input, sources, engine, &[])
}

/// Compute suggestion rows for the current input, honoring built-in and
/// user-defined `!keyword` bang shortcuts (`custom_engines` overrides built-ins).
pub fn suggest_with_custom_engines(
    input: &str,
    sources: &Sources,
    engine: &str,
    custom_engines: &[browser_settings::CustomSearchEngine],
) -> Vec<Suggestion> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut default_keys = HashSet::new();
    if let Some(bang_res) = browser_settings::try_resolve_bang_search(trimmed, custom_engines) {
        if let Ok(bang) = bang_res {
            if !bang.url.is_empty() {
                default_keys.insert(url_key(&bang.url));
            }
            rows.push(Suggestion {
                kind: SuggestionKind::Search,
                title: format!("{} · {}", bang.engine_name, bang.query),
                url: bang.url,
                tab_id: None,
                query: Some(bang.query),
            });
        }
    } else {
        match classify_input(trimmed) {
            Ok(AddressInput::Url(url)) => {
                default_keys.insert(url_key(&url));
                rows.push(Suggestion {
                    kind: SuggestionKind::Navigate,
                    title: url.clone(),
                    url,
                    tab_id: None,
                    query: None,
                });
            }
            Ok(AddressInput::Search(query)) => {
                let engine = if browser_settings::engine_by_id(engine).is_some() {
                    engine
                } else {
                    browser_settings::DEFAULT_ENGINE
                };
                let url = browser_settings::search_url(engine, &query).unwrap_or_default();
                if !url.is_empty() {
                    default_keys.insert(url_key(&url));
                }
                rows.push(Suggestion {
                    kind: SuggestionKind::Search,
                    title: query.clone(),
                    url,
                    tab_id: None,
                    query: Some(query),
                });
            }
            Err(_) => {}
        }
    }

    let needle = strip_scheme(&trimmed.to_lowercase()).to_string();
    let mut candidates = collect(sources);
    // De-duplicate by URL: the highest-priority source keeps the URL.
    candidates.sort_by_key(|candidate| candidate.order);
    let mut seen = default_keys;
    candidates.retain(|candidate| seen.insert(url_key(&candidate.url)));

    let mut scored: Vec<(u64, Candidate)> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let score = match_score(&needle, &candidate.title, &candidate.url)?;
            Some((score + candidate.weight, candidate))
        })
        .collect();
    scored.sort_by(|(a_score, a), (b_score, b)| {
        b_score
            .cmp(a_score)
            .then(a.order.cmp(&b.order))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.url.cmp(&b.url))
    });

    let room = MAX_SUGGESTIONS.saturating_sub(rows.len());
    rows.extend(
        scored
            .into_iter()
            .take(room)
            .map(|(_, candidate)| Suggestion {
                kind: candidate.kind,
                title: candidate.title,
                url: candidate.url,
                tab_id: candidate.tab_id,
                query: None,
            }),
    );
    rows
}

fn collect(sources: &Sources) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for tab in &sources.tabs {
        candidates.push(Candidate {
            kind: SuggestionKind::Tab,
            order: 0,
            title: tab.title.clone(),
            url: tab.url.clone(),
            tab_id: Some(tab.id),
            weight: 15,
        });
    }
    for bookmark in &sources.bookmarks {
        candidates.push(Candidate {
            kind: SuggestionKind::Bookmark,
            order: 1,
            title: bookmark.title.clone(),
            url: bookmark.url.clone(),
            tab_id: None,
            weight: 10,
        });
    }
    for entry in &sources.history {
        let recent = sources.now_ms.saturating_sub(entry.last_visit_ms) <= RECENT_MS;
        candidates.push(Candidate {
            kind: SuggestionKind::History,
            order: 2,
            title: entry.title.clone(),
            url: entry.url.clone(),
            tab_id: None,
            weight: u64::from(entry.visit_count.min(10)) + if recent { 5 } else { 0 },
        });
    }
    for closed in &sources.closed {
        candidates.push(Candidate {
            kind: SuggestionKind::Closed,
            order: 3,
            title: closed.title.clone(),
            url: closed.url.clone(),
            tab_id: None,
            weight: 5,
        });
    }
    candidates.retain(|candidate| !candidate.url.trim().is_empty());
    candidates
}

fn strip_scheme(value: &str) -> &str {
    let value = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .unwrap_or(value);
    value.strip_prefix("www.").unwrap_or(value)
}

/// Lowercased URL without scheme/`www.` and without a lone trailing slash.
fn url_key(url: &str) -> String {
    let lower = url.trim().to_lowercase();
    let stripped = strip_scheme(&lower);
    stripped.strip_suffix('/').unwrap_or(stripped).to_string()
}

/// Match score of the lowercase `needle`, or None when neither title nor URL
/// contains it. Highest tier wins: exact host 50, host prefix 40, word prefix in title or
/// URL path 20, plain containment 10.
fn match_score(needle: &str, title: &str, url: &str) -> Option<u64> {
    let title = title.to_lowercase();
    let url = url.to_lowercase();
    let stripped = strip_scheme(&url);
    let host_end = stripped.find(['/', '?', '#']).unwrap_or(stripped.len());
    let (host, rest) = stripped.split_at(host_end);

    if !title.contains(needle) && !stripped.contains(needle) {
        return None;
    }
    if host == needle {
        return Some(50);
    }
    if host.starts_with(needle) {
        return Some(40);
    }
    if word_start_match(&title, needle) || word_start_match(rest, needle) {
        return Some(20);
    }
    Some(10)
}

/// True when `needle` occurs at the start of `text` or right after a
/// non-alphanumeric character.
fn word_start_match(text: &str, needle: &str) -> bool {
    text.match_indices(needle).any(|(index, _)| {
        text[..index]
            .chars()
            .next_back()
            .is_none_or(|previous| !previous.is_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 100 * 24 * 60 * 60 * 1000;
    const DAY: u64 = 24 * 60 * 60 * 1000;

    fn tab(id: u64, title: &str, url: &str) -> OpenTabSource {
        OpenTabSource {
            id,
            title: title.into(),
            url: url.into(),
        }
    }

    fn bookmark(title: &str, url: &str) -> BookmarkSource {
        BookmarkSource {
            title: title.into(),
            url: url.into(),
        }
    }

    fn history(title: &str, url: &str, visits: u32, ago: u64) -> HistorySource {
        HistorySource {
            url: url.into(),
            title: title.into(),
            visit_count: visits,
            last_visit_ms: NOW - ago,
        }
    }

    fn closed(title: &str, url: &str) -> ClosedTabSource {
        ClosedTabSource {
            title: title.into(),
            url: url.into(),
        }
    }

    fn sources() -> Sources {
        Sources {
            now_ms: NOW,
            ..Sources::default()
        }
    }

    fn urls(rows: &[Suggestion]) -> Vec<&str> {
        rows.iter().map(|row| row.url.as_str()).collect()
    }

    fn kinds(rows: &[Suggestion]) -> Vec<SuggestionKind> {
        rows.iter().map(|row| row.kind).collect()
    }

    #[test]
    fn empty_and_blank_input_give_no_rows() {
        let mut data = sources();
        data.tabs.push(tab(1, "Rust", "https://rust-lang.org/"));
        assert!(suggest("", &data, "google").is_empty());
        assert!(suggest("   ", &data, "google").is_empty());
    }

    #[test]
    fn first_row_is_navigate_for_urls() {
        let rows = suggest("example.com/a", &sources(), "google");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, SuggestionKind::Navigate);
        assert_eq!(rows[0].url, "https://example.com/a");
        assert_eq!(rows[0].query, None);
        assert_eq!(rows[0].tab_id, None);
        let rows = suggest("localhost:3000", &sources(), "google");
        assert_eq!(rows[0].url, "http://localhost:3000/");
    }

    #[test]
    fn first_row_is_search_with_the_selected_engine() {
        let rows = suggest("  rust book ", &sources(), "naver");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, SuggestionKind::Search);
        assert_eq!(rows[0].title, "rust book");
        assert_eq!(rows[0].query.as_deref(), Some("rust book"));
        assert_eq!(
            rows[0].url,
            "https://search.naver.com/search.naver?query=rust%20book"
        );
        let rows = suggest("rust", &sources(), "unknown");
        assert_eq!(rows[0].url, "https://duckduckgo.com/?q=rust");
    }

    #[test]
    fn invalid_address_has_no_default_row_but_still_suggests() {
        let mut data = sources();
        data.bookmarks
            .push(bookmark("ftp site", "https://ftp.example.com/"));
        let rows = suggest("ftp://x", &data, "google");
        assert!(rows.is_empty());
        let rows = suggest("https:/", &data, "google");
        assert!(rows.is_empty());
        data.bookmarks
            .push(bookmark("Weird ftp:// notes", "https://notes.example.com/"));
        let rows = suggest("ftp://", &data, "google");
        assert_eq!(kinds(&rows), [SuggestionKind::Bookmark]);
        assert_eq!(rows[0].url, "https://notes.example.com/");
    }

    #[test]
    fn text_with_control_characters_is_not_a_default_row() {
        let rows = suggest("a\u{1}b", &sources(), "google");
        assert!(rows.is_empty());
    }

    #[test]
    fn matching_is_case_insensitive_and_strips_prefixes() {
        let mut data = sources();
        data.bookmarks
            .push(bookmark("Docs", "https://WWW.Example.com/Guide"));
        for input in [
            "EXAMPLE",
            "example.com/gui",
            "www.example",
            "https://www.exa",
        ] {
            let rows = suggest(input, &data, "google");
            assert!(
                rows.iter().any(|row| row.kind == SuggestionKind::Bookmark),
                "{input}"
            );
        }
        assert!(!suggest("zzz", &data, "google")
            .iter()
            .any(|row| row.kind == SuggestionKind::Bookmark));
        // The scheme itself does not count as part of the URL.
        let rows = suggest("htt", &data, "google");
        assert_eq!(kinds(&rows), [SuggestionKind::Search]);
    }

    #[test]
    fn scoring_tiers_host_word_and_contains() {
        let mut data = sources();
        // All bookmarks (+10): host prefix 40, word prefix 20, contains 10.
        data.bookmarks.push(bookmark("c", "https://xbarx.com/"));
        data.bookmarks
            .push(bookmark("b", "https://x.com/a/bar-baz"));
        data.bookmarks.push(bookmark("a", "https://bar.com/"));
        let rows = suggest("bar", &data, "google");
        assert_eq!(
            urls(&rows)[1..],
            [
                "https://bar.com/",
                "https://x.com/a/bar-baz",
                "https://xbarx.com/"
            ]
        );
    }

    #[test]
    fn title_word_prefix_scores_like_path_word() {
        let mut data = sources();
        data.bookmarks.push(bookmark("foobar", "https://one.com/"));
        data.bookmarks
            .push(bookmark("the bar story", "https://two.com/"));
        data.bookmarks
            .push(bookmark("bar first", "https://three.com/"));
        let rows = suggest("bar", &data, "google");
        // "bar first" and "the bar story" tie at word-prefix; titles sort.
        assert_eq!(
            urls(&rows)[1..],
            ["https://three.com/", "https://two.com/", "https://one.com/"]
        );
    }

    #[test]
    fn source_weights_decide_between_equal_matches() {
        let mut data = sources();
        data.tabs.push(tab(7, "t", "https://t.example/q"));
        data.bookmarks.push(bookmark("b", "https://b.example/q"));
        data.history
            .push(history("h", "https://h.example/q", 0, 30 * DAY));
        data.closed.push(closed("c", "https://c.example/q"));
        // Word-prefix match in the path for all: 20 + weight 15/10/0/5.
        let rows = suggest("q", &data, "google");
        assert_eq!(
            kinds(&rows),
            [
                SuggestionKind::Search,
                SuggestionKind::Tab,
                SuggestionKind::Bookmark,
                SuggestionKind::Closed,
                SuggestionKind::History,
            ]
        );
        assert_eq!(rows[1].tab_id, Some(7));
        assert_eq!(rows[1].query, None);
    }

    #[test]
    fn history_weight_caps_visits_and_adds_recency() {
        let mut data = sources();
        // All contain-only matches (10) so only weights differ.
        data.history
            .push(history("old many", "https://a.com/zxx", 50, 30 * DAY));
        data.history
            .push(history("recent few", "https://b.com/zxx", 2, DAY));
        data.history
            .push(history("recent many", "https://c.com/zxx", 11, 7 * DAY));
        data.history
            .push(history("just stale", "https://d.com/zxx", 10, 7 * DAY + 1));
        let rows = suggest("xx", &data, "google");
        // c: 10+10+5=25, b: 10+2+5=17, a: 10+10=20, d: 10+10=20 (stale);
        // a and d tie, so the title order ("just stale" < "old many") decides.
        assert_eq!(
            urls(&rows)[1..],
            [
                "https://c.com/zxx",
                "https://d.com/zxx",
                "https://a.com/zxx",
                "https://b.com/zxx"
            ]
        );
    }

    #[test]
    fn future_visit_time_counts_as_recent() {
        let mut data = sources();
        data.history.push(HistorySource {
            url: "https://a.com/zxx".into(),
            title: "a".into(),
            visit_count: 1,
            last_visit_ms: NOW + DAY,
        });
        data.history
            .push(history("b", "https://b.com/zxx", 1, 30 * DAY));
        let rows = suggest("xx", &data, "google");
        assert_eq!(urls(&rows)[1..], ["https://a.com/zxx", "https://b.com/zxx"]);
    }

    #[test]
    fn ties_break_by_source_order_then_title() {
        let mut data = sources();
        // Bookmark (10) vs history with 10 visits (10): equal score, bookmark first.
        data.history
            .push(history("Alpha", "https://h.example/zxx", 10, 30 * DAY));
        data.bookmarks
            .push(bookmark("Zulu", "https://b.example/zxx"));
        // Same score and same source: title order, case-insensitive.
        data.bookmarks
            .push(bookmark("beta", "https://b2.example/zxx"));
        data.bookmarks
            .push(bookmark("Alpha", "https://b3.example/zxx"));
        let rows = suggest("xx", &data, "google");
        let titles: Vec<_> = rows[1..].iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, ["Alpha", "beta", "Zulu", "Alpha"]);
        assert_eq!(rows[4].kind, SuggestionKind::History);
        assert_eq!(rows[1].kind, SuggestionKind::Bookmark);
    }

    #[test]
    fn duplicate_urls_keep_the_highest_priority_source() {
        let mut data = sources();
        data.closed
            .push(closed("closed copy", "https://example.com/page"));
        data.history.push(history(
            "history copy",
            "http://www.example.com/page/",
            9,
            0,
        ));
        data.bookmarks
            .push(bookmark("bookmark copy", "https://example.com/page"));
        data.tabs
            .push(tab(3, "tab copy", "HTTPS://WWW.EXAMPLE.COM/page"));
        let rows = suggest("page", &data, "google");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].kind, SuggestionKind::Tab);
        assert_eq!(rows[1].title, "tab copy");

        data.tabs.clear();
        let rows = suggest("page", &data, "google");
        assert_eq!(rows[1].kind, SuggestionKind::Bookmark);

        data.bookmarks.clear();
        let rows = suggest("page", &data, "google");
        assert_eq!(rows[1].kind, SuggestionKind::History);
        data.history.clear();
        let rows = suggest("page", &data, "google");
        assert_eq!(rows[1].kind, SuggestionKind::Closed);
    }

    #[test]
    fn priority_beats_score_when_removing_duplicates() {
        let mut data = sources();
        // The closed copy would score higher on its own, but the tab owns the URL.
        data.tabs
            .push(tab(1, "unrelated", "https://example.com/zxx"));
        data.closed.push(closed("zxx", "https://example.com/zxx"));
        let rows = suggest("zx", &data, "google");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].kind, SuggestionKind::Tab);
    }

    #[test]
    fn candidate_equal_to_the_default_url_is_removed() {
        let mut data = sources();
        data.tabs.push(tab(1, "Example", "https://example.com/"));
        data.bookmarks
            .push(bookmark("Example site", "http://www.example.com"));
        data.history
            .push(history("Other", "https://example.com/other", 1, 0));
        let rows = suggest("example.com", &data, "google");
        assert_eq!(rows[0].kind, SuggestionKind::Navigate);
        assert_eq!(
            urls(&rows),
            ["https://example.com/", "https://example.com/other"]
        );
    }

    #[test]
    fn search_url_candidates_are_removed_from_search_rows() {
        let mut data = sources();
        data.history.push(history(
            "rust - Google",
            "https://www.google.com/search?q=rust",
            3,
            0,
        ));
        let rows = suggest("rust", &data, "google");
        assert_eq!(kinds(&rows), [SuggestionKind::Search]);
    }

    #[test]
    fn rows_are_capped_at_eight_including_the_default() {
        let mut data = sources();
        for index in 0..6 {
            data.tabs.push(tab(
                index,
                &format!("tab {index}"),
                &format!("https://t{index}.com/zxx"),
            ));
            data.bookmarks.push(bookmark(
                &format!("bm {index}"),
                &format!("https://b{index}.com/zxx"),
            ));
        }
        let rows = suggest("xx", &data, "google");
        assert_eq!(rows.len(), MAX_SUGGESTIONS);
        assert_eq!(rows[0].kind, SuggestionKind::Search);
        assert!(rows[1..=6]
            .iter()
            .all(|row| row.kind == SuggestionKind::Tab));
        assert_eq!(rows[7].kind, SuggestionKind::Bookmark);

        // A URL default row also counts toward the cap.
        let mut data = sources();
        for index in 0..20 {
            data.history
                .push(history("h", &format!("https://example.com/p{index}"), 1, 0));
        }
        assert_eq!(suggest("example.com", &data, "google").len(), 8);
    }

    #[test]
    fn candidates_with_empty_urls_or_no_match_are_ignored() {
        let mut data = sources();
        data.bookmarks.push(bookmark("rust", ""));
        data.bookmarks
            .push(bookmark("python", "https://python.org/"));
        let rows = suggest("rust", &data, "google");
        assert_eq!(kinds(&rows), [SuggestionKind::Search]);
    }

    #[test]
    fn korean_titles_match_case_insensitively() {
        let mut data = sources();
        data.bookmarks
            .push(bookmark("나루 브라우저 안내", "https://naru.example/guide"));
        let rows = suggest("브라우저", &data, "google");
        assert_eq!(rows[1].kind, SuggestionKind::Bookmark);
    }

    #[test]
    fn payload_json_omits_absent_fields() {
        let mut data = sources();
        data.tabs.push(tab(5, "Rust", "https://rust-lang.org/"));
        data.closed.push(closed("Rusty", "https://rusty.example/"));
        let rows = suggest("rust", &data, "bing");
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                {"kind": "search", "title": "rust",
                 "url": "https://www.bing.com/search?q=rust", "query": "rust"},
                {"kind": "tab", "title": "Rust", "url": "https://rust-lang.org/", "tab_id": 5},
                {"kind": "closed", "title": "Rusty", "url": "https://rusty.example/"},
            ])
        );
        let navigate = serde_json::to_value(suggest("a.dev", &sources(), "bing")).unwrap();
        assert_eq!(
            navigate,
            serde_json::json!([{"kind": "navigate", "title": "https://a.dev/", "url": "https://a.dev/"}])
        );
    }

    #[test]
    fn bench_omnibox_ranking() {
        let mut data = sources();
        for i in 0..250 {
            data.history.push(history(
                &format!("Rust doc page {i}"),
                &format!("https://docs.example.org/item/{i}"),
                (i % 20) + 1,
                DAY,
            ));
        }
        data.bookmarks
            .push(bookmark("Naru Exact", "https://naru.dev/"));
        let t0 = std::time::Instant::now();
        let rows = suggest("naru.dev", &data, "google");
        assert!(!rows.is_empty());
        assert_eq!(rows[0].url, "https://naru.dev/");
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn bang_keywords_resolve_built_ins_and_custom_overrides() {
        let data = sources();
        let builtin = suggest("!g rust async", &data, "duckduckgo");
        assert_eq!(builtin[0].kind, SuggestionKind::Search);
        assert_eq!(builtin[0].query.as_deref(), Some("rust async"));
        assert_eq!(
            builtin[0].url,
            "https://www.google.com/search?q=rust%20async"
        );

        let yt = suggest("!yt lofi study", &data, "duckduckgo");
        assert_eq!(
            yt[0].url,
            "https://www.youtube.com/results?search_query=lofi%20study"
        );

        let custom = vec![browser_settings::CustomSearchEngine {
            keyword: "g".to_string(),
            name: "Custom Search".to_string(),
            url_template: "https://custom.example.org/search?q={query}".to_string(),
        }];
        let overridden = suggest_with_custom_engines("!g rust", &data, "duckduckgo", &custom);
        assert_eq!(overridden[0].title, "Custom Search · rust");
        assert_eq!(
            overridden[0].url,
            "https://custom.example.org/search?q=rust"
        );

        // Control and BiDi chars in bang query must emit NO search row.
        let ctrl_bang = suggest("!g bad\u{0001}query", &data, "duckduckgo");
        assert!(ctrl_bang.is_empty());
        let bidi_bang = suggest("!g spoof\u{202E}txt", &data, "duckduckgo");
        assert!(bidi_bang.is_empty());
    }
}
