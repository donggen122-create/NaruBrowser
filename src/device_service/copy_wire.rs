use std::collections::BTreeSet;

use serde_json::Value;
use url::Url;

use super::{fields, valid_transfer_id};

pub(crate) const MAX_VALUE_BYTES: usize = 40_000;
pub(crate) const MAX_BOOKMARK_TITLE_UNITS: usize = 512;
pub(crate) const MAX_GROUP_NAME_UNITS: usize = 80;
pub(crate) const SHORTCUTS_ID: &str = "naru-newtab-shortcuts-v1";
const MAX_URL_UNITS: usize = 8192;
const MAX_DEPTH: usize = 5;
const MAX_NODES: usize = 200;
const BOOKMARK_KIND: &str = "naru_bookmark_v1";
const FOLDER_KIND: &str = "naru_bookmark_folder_v1";
const GROUP_KIND: &str = "naru_saved_tab_group_v1";
const GROUP_PREFIX: &str = "naru-tabgroup-";
const SHORTCUTS_KIND: &str = "naru_newtab_shortcuts_v1";
const MAX_GROUP_TITLE_UNITS: usize = 200;
const MAX_GROUP_TABS: usize = 100;
const MAX_SHORTCUTS: usize = 12;
const MAX_SHORTCUT_TITLE_UNITS: usize = 80;
const MAX_SHORTCUT_URL_UNITS: usize = 2048;

pub(crate) fn valid_group_object_id(id: &str) -> bool {
    id.strip_prefix(GROUP_PREFIX).is_some_and(valid_transfer_id)
}

pub(crate) fn bookmark(value: &Value) -> Option<(&'static str, &str)> {
    let title = value["title"].as_str()?;
    if !valid_name(title, MAX_BOOKMARK_TITLE_UNITS) {
        return None;
    }
    let mut nodes = 0;
    let mut bookmarks = 0;
    match value["kind"].as_str() {
        Some(BOOKMARK_KIND)
            if fields(value, &["kind", "title", "url"]) && valid_url(&value["url"]) =>
        {
            Some(("bookmark", title))
        }
        Some(FOLDER_KIND)
            if fields(value, &["kind", "title", "children"])
                && valid_children(&value["children"], 1, &mut nodes, &mut bookmarks)
                && bookmarks > 0
                && within_copy_size(value) =>
        {
            Some(("folder", title))
        }
        _ => None,
    }
}

pub(crate) fn group_name(value: &Value) -> Option<&str> {
    if !fields(value, &["kind", "name", "title", "color", "tabs"]) || value["kind"] != GROUP_KIND {
        return None;
    }
    let name = value["name"].as_str()?;
    let valid = valid_name(name, MAX_GROUP_NAME_UNITS)
        && value["title"]
            .as_str()
            .is_some_and(|title| title.encode_utf16().count() <= MAX_GROUP_TITLE_UNITS)
        && matches!(
            value["color"].as_str(),
            Some(
                "grey"
                    | "blue"
                    | "red"
                    | "yellow"
                    | "green"
                    | "pink"
                    | "purple"
                    | "cyan"
                    | "orange"
            )
        )
        && value["tabs"].as_array().is_some_and(|tabs| {
            (1..=MAX_GROUP_TABS).contains(&tabs.len())
                && tabs
                    .iter()
                    .all(|tab| fields(tab, &["url"]) && valid_url(&tab["url"]))
        })
        && within_copy_size(value);
    valid.then_some(name)
}

pub(crate) fn valid_shortcuts_value(value: &Value, canonical: bool) -> bool {
    if !fields(value, &["kind", "links"]) || value["kind"] != SHORTCUTS_KIND {
        return false;
    }
    let mut urls = BTreeSet::new();
    value["links"].as_array().is_some_and(|links| {
        (1..=MAX_SHORTCUTS).contains(&links.len())
            && links.iter().all(|link| {
                fields(link, &["title", "url"])
                    && link["title"]
                        .as_str()
                        .is_some_and(|title| valid_name(title, MAX_SHORTCUT_TITLE_UNITS))
                    && link["url"].as_str().is_some_and(|raw| {
                        raw.encode_utf16().count() <= MAX_SHORTCUT_URL_UNITS
                            && web_url(raw).is_some_and(|url| {
                                url.as_str().encode_utf16().count() <= MAX_SHORTCUT_URL_UNITS
                                    && (!canonical || url.as_str() == raw)
                                    && urls.insert(url)
                            })
                    })
            })
    }) && within_copy_size(value)
}

fn within_copy_size(value: &Value) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_VALUE_BYTES)
}

pub(crate) fn valid_name(title: &str, limit: usize) -> bool {
    // Keep the exact normalized title produced by JavaScript String.prototype.trim.
    let trimmed =
        title.trim_matches(|c: char| (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}');
    trimmed == title && !title.is_empty() && title.encode_utf16().count() <= limit
}

fn valid_url(value: &Value) -> bool {
    let Some(url) = value.as_str() else {
        return false;
    };
    url.encode_utf16().count() <= MAX_URL_UNITS
        && web_url(url).is_some_and(|parsed| parsed.as_str() == url)
}

fn web_url(url: &str) -> Option<Url> {
    Url::parse(url).ok().filter(|parsed| {
        matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none()
    })
}

fn valid_children(value: &Value, depth: usize, nodes: &mut usize, bookmarks: &mut usize) -> bool {
    depth <= MAX_DEPTH
        && value.as_array().is_some_and(|children| {
            children.iter().all(|child| {
                *nodes += 1;
                if *nodes > MAX_NODES
                    || !child["title"]
                        .as_str()
                        .is_some_and(|title| valid_name(title, MAX_BOOKMARK_TITLE_UNITS))
                {
                    return false;
                }
                match child["type"].as_str() {
                    Some("bookmark") => {
                        *bookmarks += 1;
                        fields(child, &["type", "title", "url"]) && valid_url(&child["url"])
                    }
                    Some("folder") => {
                        fields(child, &["type", "title", "children"])
                            && valid_children(&child["children"], depth + 1, nodes, bookmarks)
                    }
                    _ => false,
                }
            })
        })
}
