use std::collections::HashSet;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

/// Provider and catalog ID are one selection; an ID alone is ambiguous.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub provider: crate::ai::Provider,
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultModel {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(untagged)]
    Fixed(ModelChoice),
}

// IDs cross a JSON/JavaScript boundary, so they must be exact IEEE-754 integers.
const MAX_TAB_ID: u64 = 9_007_199_254_740_991;
pub(crate) const MAX_SESSION_TABS: usize = 32;
pub(crate) const MAX_SESSION_BOOKMARKS: usize = 10_000;
pub(crate) const MAX_TAB_GROUPS: usize = 32;
pub(crate) const MAX_CLOSED_TABS: usize = 10;
const MAX_GROUP_TITLE_CHARS: usize = 64;
const MAX_URL_BYTES: usize = 8192;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    pub id: u64,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub group_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupColor {
    Grey,
    Blue,
    Red,
    Yellow,
    Green,
    Pink,
    Purple,
    Cyan,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: u64,
    pub title: String,
    pub color: GroupColor,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedTab {
    pub title: String,
    pub url: String,
    pub pinned: bool,
    pub index: usize,
    pub group_id: Option<u64>,
    pub closed_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserState {
    #[serde(deserialize_with = "deserialize_tabs")]
    pub tabs: Vec<Tab>,
    pub active_id: u64,
    #[serde(deserialize_with = "deserialize_bookmarks")]
    pub bookmarks: Vec<Bookmark>,
    pub next_id: u64,
    #[serde(default, deserialize_with = "deserialize_groups")]
    pub groups: Vec<TabGroup>,
    /// Most recently closed tab is last.
    #[serde(default, deserialize_with = "deserialize_closed")]
    pub closed: Vec<ClosedTab>,
    #[serde(default)]
    pub next_group_id: u64,
}

fn deserialize_groups<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<TabGroup>, D::Error> {
    deserialize_bounded_vec::<D, TabGroup, MAX_TAB_GROUPS>(deserializer)
}

fn deserialize_closed<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ClosedTab>, D::Error> {
    deserialize_bounded_vec::<D, ClosedTab, MAX_CLOSED_TABS>(deserializer)
}

fn deserialize_tabs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Tab>, D::Error> {
    deserialize_bounded_vec::<D, Tab, MAX_SESSION_TABS>(deserializer)
}

fn deserialize_bookmarks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Bookmark>, D::Error> {
    deserialize_bounded_vec::<D, Bookmark, MAX_SESSION_BOOKMARKS>(deserializer)
}

fn deserialize_bounded_vec<'de, D, T, const LIMIT: usize>(
    deserializer: D,
) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct BoundedVisitor<T, const LIMIT: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const LIMIT: usize> serde::de::Visitor<'de>
        for BoundedVisitor<T, LIMIT>
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "an array containing at most {LIMIT} entries")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Vec<T>, A::Error> {
            // Do not trust a deserializer's size hint or allocate its entire array.
            let mut values =
                Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(LIMIT).min(128));
            while values.len() < LIMIT {
                match sequence.next_element()? {
                    Some(value) => values.push(value),
                    None => return Ok(values),
                }
            }
            if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom(format!(
                    "세션 항목 수가 상한 {LIMIT}개를 넘습니다."
                )));
            }
            Ok(values)
        }
    }
    deserializer.deserialize_seq(BoundedVisitor::<T, LIMIT>(std::marker::PhantomData))
}

impl Default for BrowserState {
    fn default() -> Self {
        Self {
            tabs: vec![Tab {
                id: 1,
                title: "새 탭".into(),
                url: "about:blank".into(),
                pinned: false,
                group_id: None,
            }],
            active_id: 1,
            bookmarks: Vec::new(),
            next_id: 2,
            groups: Vec::new(),
            closed: Vec::new(),
            next_group_id: 1,
        }
    }
}

impl BrowserState {
    pub fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == self.active_id)
    }

    pub fn open_tab(&mut self, url: String) -> u64 {
        let id = self.open_background_tab(url);
        self.active_id = id;
        id
    }

    /// Allocate a tab without changing the user's active tab or its position.
    /// Callers enforce the tab limit before allocating a native controller.
    pub fn open_background_tab(&mut self, url: String) -> u64 {
        let used: HashSet<u64> = self.tabs.iter().map(|tab| tab.id).collect();
        let id = available_id(self.next_id, &used);
        self.next_id = following_id(id);
        let url = validated_url(&url).unwrap_or_else(|_| "about:blank".into());
        self.tabs.push(Tab {
            id,
            title: if url == "about:blank" {
                "새 탭".into()
            } else {
                url.clone()
            },
            url,
            pinned: false,
            group_id: None,
        });
        id
    }

    /// Close a tab, recording it with `closed_at_ms = 0`. Prefer [`Self::close_tab_at`].
    pub fn close_tab(&mut self, id: u64) -> Option<u64> {
        self.close_tab_at(id, 0)
    }

    /// Returns the active tab after closing, or None if the requested ID did not exist.
    pub fn close_tab_at(&mut self, id: u64, now_ms: u64) -> Option<u64> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let was_active = self.active_id == id;
        self.take_tab(index, now_ms);
        self.after_removal(index, was_active);
        Some(self.active_id)
    }

    /// Remove the tab at `index` and record it in the closed list (blank tabs are skipped).
    fn take_tab(&mut self, index: usize, now_ms: u64) {
        let tab = self.tabs.remove(index);
        if tab.url != "about:blank" {
            self.closed.push(ClosedTab {
                title: tab.title,
                url: tab.url,
                pinned: tab.pinned,
                index,
                group_id: tab.group_id,
                closed_at_ms: now_ms,
            });
            if self.closed.len() > MAX_CLOSED_TABS {
                let excess = self.closed.len() - MAX_CLOSED_TABS;
                self.closed.drain(..excess);
            }
        }
    }

    fn after_removal(&mut self, index: usize, was_active: bool) {
        if self.tabs.is_empty() {
            self.open_tab("about:blank".into());
        } else if was_active || self.active().is_none() {
            self.active_id = self.tabs[index.min(self.tabs.len() - 1)].id;
        }
        self.repair_groups();
    }

    /// Reopen the most recently closed tab. `Ok(None)` when nothing was closed; an error
    /// (leaving the list untouched) at the tab limit.
    pub fn restore_closed(&mut self) -> Result<Option<u64>, String> {
        if self.closed.is_empty() {
            return Ok(None);
        }
        self.ensure_tab_capacity()?;
        let closed = self.closed.pop().expect("checked non-empty");
        let pinned_count = self.pinned_count();
        let group = if closed.pinned {
            None
        } else {
            closed
                .group_id
                .filter(|id| self.groups.iter().any(|group| group.id == *id))
        };
        let mut position = if closed.pinned {
            closed.index.min(pinned_count)
        } else {
            closed.index.clamp(pinned_count, self.tabs.len())
        };
        if let Some(group_id) = group {
            if let Some((start, end)) = self.group_span(group_id) {
                position = position.clamp(start, end);
            }
        } else if !closed.pinned {
            position = self.outside_groups(position);
        }
        let id = self.allocate_tab_id();
        self.tabs.insert(
            position,
            Tab {
                id,
                title: closed.title,
                url: validated_url(&closed.url).unwrap_or_else(|_| "about:blank".into()),
                pinned: closed.pinned,
                group_id: group,
            },
        );
        self.active_id = id;
        self.repair_groups();
        Ok(Some(id))
    }

    /// Move `id` before `before` (or to the end). See the tab model contract for the
    /// pinned-section and group-boundary rules.
    pub fn move_tab(&mut self, id: u64, before: Option<u64>) -> Result<(), String> {
        let index = self.index_of(id)?;
        if let Some(before) = before {
            if before == id {
                return Ok(());
            }
            self.index_of(before)?;
        }
        let mut tab = self.tabs.remove(index);
        let mut position = match before {
            Some(before) => self
                .tabs
                .iter()
                .position(|other| other.id == before)
                .expect("validated above"),
            None => self.tabs.len(),
        };
        let pinned_count = self.pinned_count();
        position = if tab.pinned {
            position.min(pinned_count)
        } else {
            position.max(pinned_count)
        };
        if position == index {
            // Dropped where it already is: nothing changes, group membership included.
            self.tabs.insert(index, tab);
            return Ok(());
        }
        tab.group_id = if tab.pinned || position == 0 || position >= self.tabs.len() {
            None
        } else {
            match (
                self.tabs[position - 1].group_id,
                self.tabs[position].group_id,
            ) {
                (Some(left), Some(right)) if left == right => Some(left),
                _ => None,
            }
        };
        self.tabs.insert(position, tab);
        self.repair_groups();
        Ok(())
    }

    /// Pin or unpin a tab. Pinned tabs leave their group and go to the end of the pinned
    /// section; unpinned ones go to the start of the regular section.
    pub fn set_pinned(&mut self, id: u64, pinned: bool) -> Result<(), String> {
        let index = self.index_of(id)?;
        if self.tabs[index].pinned == pinned {
            return Ok(());
        }
        let mut tab = self.tabs.remove(index);
        tab.pinned = pinned;
        tab.group_id = None;
        let position = self.pinned_count();
        self.tabs.insert(position, tab);
        self.repair_groups();
        Ok(())
    }

    /// Insert a copy right after the original and activate it.
    pub fn duplicate_tab(&mut self, id: u64) -> Result<u64, String> {
        let index = self.index_of(id)?;
        self.ensure_tab_capacity()?;
        let source = self.tabs[index].clone();
        let new_id = self.allocate_tab_id();
        self.tabs.insert(
            index + 1,
            Tab {
                id: new_id,
                title: source.title,
                url: source.url,
                pinned: false,
                group_id: source.group_id,
            },
        );
        self.active_id = new_id;
        self.repair_groups();
        Ok(new_id)
    }

    pub fn create_group(
        &mut self,
        tab_ids: &[u64],
        title: &str,
        color: GroupColor,
    ) -> Result<u64, String> {
        if tab_ids.is_empty() {
            return Err("그룹에 넣을 탭을 선택해 주세요.".into());
        }
        if self.groups.len() >= MAX_TAB_GROUPS {
            return Err(format!(
                "탭 그룹은 최대 {MAX_TAB_GROUPS}개까지 만들 수 있습니다."
            ));
        }
        let selected: HashSet<u64> = tab_ids.iter().copied().collect();
        for id in &selected {
            let index = self.index_of(*id)?;
            if self.tabs[index].pinned {
                return Err("고정한 탭은 그룹에 넣을 수 없습니다.".into());
            }
        }
        let used: HashSet<u64> = self.groups.iter().map(|group| group.id).collect();
        let group_id = available_id(self.next_group_id, &used);
        self.next_group_id = following_id(group_id);
        self.groups.push(TabGroup {
            id: group_id,
            title: clean_group_title(title),
            color,
            collapsed: false,
        });
        let first = self
            .tabs
            .iter()
            .position(|tab| selected.contains(&tab.id))
            .expect("validated above");
        let before_first = self.tabs[..first]
            .iter()
            .filter(|tab| !selected.contains(&tab.id))
            .count();
        let (mut block, mut tabs): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut self.tabs)
            .into_iter()
            .partition(|tab| selected.contains(&tab.id));
        for tab in &mut block {
            tab.group_id = Some(group_id);
        }
        tabs.splice(before_first..before_first, block);
        self.tabs = tabs;
        self.repair_groups();
        Ok(group_id)
    }

    pub fn rename_group(&mut self, group_id: u64, title: &str) -> Result<(), String> {
        let title = clean_group_title(title);
        self.group_mut(group_id)?.title = title;
        Ok(())
    }

    pub fn set_group_color(&mut self, group_id: u64, color: GroupColor) -> Result<(), String> {
        self.group_mut(group_id)?.color = color;
        Ok(())
    }

    /// Returns the collapsed state afterwards. A group holding the active tab stays expanded.
    pub fn toggle_group_collapsed(&mut self, group_id: u64) -> Result<bool, String> {
        let group = self.group_mut(group_id)?;
        group.collapsed = !group.collapsed;
        self.repair_groups();
        Ok(self.group_mut(group_id)?.collapsed)
    }

    /// Remove the group but keep its tabs in place.
    pub fn ungroup(&mut self, group_id: u64) -> Result<(), String> {
        self.group_mut(group_id)?;
        for tab in &mut self.tabs {
            if tab.group_id == Some(group_id) {
                tab.group_id = None;
            }
        }
        self.repair_groups();
        Ok(())
    }

    /// Close every tab of the group, recording each. Returns the active tab afterwards.
    pub fn close_group(&mut self, group_id: u64, now_ms: u64) -> Result<u64, String> {
        self.group_mut(group_id)?;
        let first = self
            .tabs
            .iter()
            .position(|tab| tab.group_id == Some(group_id))
            .unwrap_or(0);
        let was_active = self
            .active()
            .is_some_and(|tab| tab.group_id == Some(group_id));
        // Back to front so each record keeps its original index and restoring the
        // most recent one first rebuilds the original order.
        for index in (0..self.tabs.len()).rev() {
            if self.tabs[index].group_id == Some(group_id) {
                self.take_tab(index, now_ms);
            }
        }
        self.after_removal(first, was_active);
        Ok(self.active_id)
    }

    fn index_of(&self, id: u64) -> Result<usize, String> {
        self.tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or_else(|| "해당 탭을 찾을 수 없습니다.".to_string())
    }

    fn group_mut(&mut self, group_id: u64) -> Result<&mut TabGroup, String> {
        self.groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .ok_or_else(|| "해당 탭 그룹을 찾을 수 없습니다.".to_string())
    }

    fn ensure_tab_capacity(&self) -> Result<(), String> {
        if self.tabs.len() >= MAX_SESSION_TABS {
            Err(format!(
                "탭은 최대 {MAX_SESSION_TABS}개까지 열 수 있습니다."
            ))
        } else {
            Ok(())
        }
    }

    fn allocate_tab_id(&mut self) -> u64 {
        let used: HashSet<u64> = self.tabs.iter().map(|tab| tab.id).collect();
        let id = available_id(self.next_id, &used);
        self.next_id = following_id(id);
        id
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.pinned).count()
    }

    /// Half-open index range `[start, end)` of the group's tabs.
    fn group_span(&self, group_id: u64) -> Option<(usize, usize)> {
        let start = self
            .tabs
            .iter()
            .position(|tab| tab.group_id == Some(group_id))?;
        let end = self
            .tabs
            .iter()
            .rposition(|tab| tab.group_id == Some(group_id))?
            + 1;
        Some((start, end))
    }

    /// If inserting at `position` would land strictly inside a group, move it to the
    /// group's end.
    fn outside_groups(&self, position: usize) -> usize {
        if position == 0 || position >= self.tabs.len() {
            return position;
        }
        match (
            self.tabs[position - 1].group_id,
            self.tabs[position].group_id,
        ) {
            (Some(left), Some(right)) if left == right => {
                self.group_span(left).map_or(position, |(_, end)| end)
            }
            _ => position,
        }
    }

    /// Re-establish the group invariants: no pinned/dangling group references, pinned tabs
    /// first, group tabs contiguous at the group's first tab, no empty groups, valid
    /// titles and counters, and the active tab's group expanded.
    fn repair_groups(&mut self) {
        let mut seen = HashSet::new();
        self.groups
            .retain(|group| group.id != 0 && group.id <= MAX_TAB_ID && seen.insert(group.id));
        self.groups.truncate(MAX_TAB_GROUPS);
        for group in &mut self.groups {
            group.title = clean_group_title(&group.title);
        }
        let known: HashSet<u64> = self.groups.iter().map(|group| group.id).collect();
        for tab in &mut self.tabs {
            if tab.pinned || tab.group_id.is_some_and(|id| !known.contains(&id)) {
                tab.group_id = None;
            }
        }
        let (pinned, regular): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut self.tabs)
            .into_iter()
            .partition(|tab| tab.pinned);
        let mut ordered = pinned;
        let mut placed = HashSet::new();
        for (index, tab) in regular.iter().enumerate() {
            match tab.group_id {
                None => ordered.push(tab.clone()),
                Some(group_id) => {
                    if placed.insert(group_id) {
                        ordered.extend(
                            regular[index..]
                                .iter()
                                .filter(|other| other.group_id == Some(group_id))
                                .cloned(),
                        );
                    }
                }
            }
        }
        self.tabs = ordered;
        let tabs = &self.tabs;
        self.groups
            .retain(|group| tabs.iter().any(|tab| tab.group_id == Some(group.id)));
        let used: HashSet<u64> = self.groups.iter().map(|group| group.id).collect();
        self.next_group_id = available_id(self.next_group_id, &used);
        if let Some(group_id) = self.active().and_then(|tab| tab.group_id) {
            if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
                group.collapsed = false;
            }
        }
    }

    pub fn activate(&mut self, id: u64) -> bool {
        if self.tabs.iter().any(|tab| tab.id == id) {
            self.active_id = id;
            self.repair_groups();
            true
        } else {
            false
        }
    }

    /// Ignore unsupported destinations, including navigation events from external pages.
    pub fn update_navigation(&mut self, id: u64, url: String, title: Option<String>) {
        let Ok(url) = validated_url(&url) else { return };
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            tab.url = url;
            if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                tab.title = title;
            }
        }
    }

    /// Returns whether the active page is bookmarked after the change.
    pub fn toggle_bookmark(&mut self) -> bool {
        let Some(tab) = self.active().cloned() else {
            return false;
        };
        if self
            .bookmarks
            .iter()
            .any(|bookmark| bookmark.url == tab.url)
        {
            self.bookmarks.retain(|bookmark| bookmark.url != tab.url);
            false
        } else {
            self.bookmarks.push(Bookmark {
                title: if tab.title.trim().is_empty() {
                    tab.url.clone()
                } else {
                    tab.title
                },
                url: tab.url,
            });
            true
        }
    }

    pub fn active_is_bookmarked(&self) -> bool {
        self.active().is_some_and(|tab| {
            self.bookmarks
                .iter()
                .any(|bookmark| bookmark.url == tab.url)
        })
    }

    /// Repair structural inconsistencies while preserving tab order and usable entries.
    pub fn normalize(&mut self) {
        let mut used = HashSet::new();
        let reserved: HashSet<u64> = self
            .tabs
            .iter()
            .map(|tab| tab.id)
            .filter(|id| *id != 0 && *id <= MAX_TAB_ID)
            .collect();
        let mut replacement_ids = reserved.clone();
        let mut candidate = self.next_id.max(1);
        for tab in &mut self.tabs {
            if tab.id == 0 || tab.id > MAX_TAB_ID || !used.insert(tab.id) {
                let id = available_id(candidate, &replacement_ids);
                tab.id = id;
                used.insert(id);
                replacement_ids.insert(id);
                candidate = following_id(id);
            }
            tab.url = validated_url(&tab.url).unwrap_or_else(|_| "about:blank".into());
            if tab.title.trim().is_empty() {
                tab.title = if tab.url == "about:blank" {
                    "새 탭".into()
                } else {
                    tab.url.clone()
                };
            }
        }
        self.next_id = available_id(self.next_id, &replacement_ids);
        if self.tabs.is_empty() {
            self.open_tab("about:blank".into());
        } else if self.active().is_none() {
            self.active_id = self.tabs[0].id;
        }

        let mut urls = HashSet::new();
        self.bookmarks.retain_mut(|bookmark| {
            let Ok(url) = validated_url(&bookmark.url) else {
                return false;
            };
            bookmark.url = url;
            if bookmark.title.trim().is_empty() {
                bookmark.title = bookmark.url.clone();
            }
            urls.insert(bookmark.url.clone())
        });

        self.closed.retain_mut(|closed| {
            let Ok(url) = validated_url(&closed.url) else {
                return false;
            };
            if url == "about:blank" {
                return false;
            }
            closed.url = url;
            if closed.title.trim().is_empty() {
                closed.title = closed.url.clone();
            }
            if closed.pinned {
                closed.group_id = None;
            }
            true
        });
        if self.closed.len() > MAX_CLOSED_TABS {
            let excess = self.closed.len() - MAX_CLOSED_TABS;
            self.closed.drain(..excess);
        }
        self.repair_groups();
    }
}

fn clean_group_title(title: &str) -> String {
    title.trim().chars().take(MAX_GROUP_TITLE_CHARS).collect()
}

fn following_id(id: u64) -> u64 {
    if id >= MAX_TAB_ID {
        1
    } else {
        id + 1
    }
}

fn available_id(start: u64, used: &HashSet<u64>) -> u64 {
    let mut candidate = if start == 0 || start > MAX_TAB_ID {
        1
    } else {
        start
    };
    while used.contains(&candidate) {
        candidate = following_id(candidate);
    }
    candidate
}

/// What the user typed into the address bar: a page to open or text to search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressInput {
    Url(String),
    Search(String),
}

/// Address-bar input accepts web URLs and local development hosts; other text is searched
/// with DuckDuckGo. Callers that let the user choose a search engine use [`classify_input`].
pub fn normalize_input(input: &str) -> Result<String, String> {
    match classify_input(input)? {
        AddressInput::Url(url) => Ok(url),
        AddressInput::Search(query) => validated_url(&format!(
            "https://duckduckgo.com/?q={}",
            utf8_percent_encode(&query, NON_ALPHANUMERIC)
        )),
    }
}

/// Decide whether the input is a web address (returned normalized) or a search query
/// (returned trimmed). Invalid addresses are errors rather than searches.
pub fn classify_input(input: &str) -> Result<AddressInput, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("주소 또는 검색어를 입력해 주세요.".into());
    }
    if input.len() > MAX_URL_BYTES || input.chars().any(char::is_control) {
        return Err("주소 또는 검색어가 너무 길거나 제어 문자를 포함하고 있습니다.".into());
    }
    if input.eq_ignore_ascii_case("about:blank") {
        return Ok(AddressInput::Url("about:blank".into()));
    }
    if input.starts_with("//") {
        return validated_url(&format!("https:{input}")).map(AddressInput::Url);
    }
    let looks_like_host = host_candidate(input);
    if let Some((scheme, _)) = input.split_once(':') {
        if is_scheme(scheme) && !looks_like_host {
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                if !input[scheme.len() + 1..].starts_with("//") {
                    return Err("웹 주소는 http:// 또는 https://로 입력해 주세요.".into());
                }
                return validated_url(input).map(AddressInput::Url);
            }
            return Err("http, https, about:blank 주소만 열 수 있습니다.".into());
        }
    }
    if looks_like_host {
        let parsed = Url::parse(&format!("https://{input}"))
            .map_err(|_| "올바른 웹 주소와 포트 번호를 입력해 주세요.".to_string())?;
        let local = match parsed.host() {
            Some(Host::Domain(host)) => host == "localhost" || host.ends_with(".localhost"),
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        let scheme = if local { "http" } else { "https" };
        return validated_url(&format!("{scheme}://{input}")).map(AddressInput::Url);
    }
    Ok(AddressInput::Search(input.to_string()))
}

fn is_scheme(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn host_candidate(input: &str) -> bool {
    if input.chars().any(char::is_whitespace) || input.contains("://") {
        return false;
    }
    let authority = input.split(['/', '?', '#']).next().unwrap_or("");
    if authority.starts_with('[') {
        return true;
    }
    let host = authority.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || (host.contains('.')
            && !host.contains('@')
            && host
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-')))
}

fn validated_url(input: &str) -> Result<String, String> {
    if input.len() > MAX_URL_BYTES || input.chars().any(char::is_control) {
        return Err("올바른 웹 주소를 입력해 주세요.".into());
    }
    if input.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".into());
    }
    let parsed = Url::parse(input).map_err(|_| "올바른 웹 주소를 입력해 주세요.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err("http, https, about:blank 주소만 열 수 있습니다.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("사용자 이름이나 암호를 포함한 주소는 지원하지 않습니다.".into());
    }
    let normalized = parsed.to_string();
    if normalized.len() > MAX_URL_BYTES {
        return Err("인코딩된 웹 주소가 너무 깁니다.".into());
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_searches_are_distinguished() {
        for (input, expected) in [
            ("example.com", "https://example.com/"),
            ("example.com:8443/path", "https://example.com:8443/path"),
            ("localhost", "http://localhost/"),
            ("localhost:3000", "http://localhost:3000/"),
            ("127.0.0.1:8000/a", "http://127.0.0.1:8000/a"),
            ("[::1]:3000", "http://[::1]:3000/"),
            ("HTTPS://EXAMPLE.COM", "https://example.com/"),
            ("about:blank", "about:blank"),
        ] {
            assert_eq!(normalize_input(input).unwrap(), expected, "{input}");
        }
        for input in [
            "rust browser",
            "example.com tutorial",
            "한글 검색",
            "rust & c++",
        ] {
            let result = normalize_input(input).unwrap();
            let parsed = Url::parse(&result).unwrap();
            assert_eq!(parsed.host_str(), Some("duckduckgo.com"));
            assert_eq!(
                parsed.query_pairs().find(|(key, _)| key == "q").unwrap().1,
                input
            );
        }
    }

    #[test]
    fn unsupported_schemes_and_invalid_ports_are_rejected() {
        for input in [
            "",
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,hello",
            "file:///C:/secret",
            "custom://page",
            "about:config",
            "about:blank#other",
            "http://",
            "https:example.com",
            "example.com:99999",
            "localhost:abc",
            "https://user:password@example.com",
            "https://user@example.com",
            "//user:password@example.com",
            "http://exa\nmple.com",
        ] {
            assert!(normalize_input(input).is_err(), "{input}");
        }
    }

    #[test]
    fn closing_tabs_keeps_a_valid_active_tab() {
        let mut state = BrowserState::default();
        let first = state.active_id;
        let second = state.open_tab("https://example.com/".into());
        let third = state.open_tab("https://example.org/".into());
        state.activate(second);
        assert_eq!(state.close_tab(second), Some(third));
        assert_eq!(state.close_tab(first), Some(third));
        let replacement = state.close_tab(third).unwrap();
        assert_ne!(replacement, third);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.active().unwrap().url, "about:blank");
        assert_eq!(state.close_tab(u64::MAX), None);
        assert!(!state.activate(u64::MAX));
    }

    #[test]
    fn background_tabs_preserve_selection_and_use_normal_id_and_url_rules() {
        let mut state = BrowserState::default();
        let active = state.active_id;
        let first = state.open_background_tab("HTTPS://EXAMPLE.COM".into());
        assert_eq!(state.active_id, active);
        assert_eq!(state.tabs.last().unwrap().url, "https://example.com/");
        assert_ne!(first, active);
        // Discarding a provisional controller does not recycle its ID.
        state.close_tab(first);
        let second = state.open_background_tab("javascript:bad".into());
        assert_ne!(second, first);
        assert_eq!(state.active_id, active);
        assert_eq!(state.tabs.last().unwrap().url, "about:blank");
    }

    #[test]
    fn normalization_preserves_order_and_repairs_duplicate_ids() {
        let mut state = BrowserState::default();
        state.tabs.push(state.tabs[0].clone());
        state.tabs.push(Tab {
            id: 0,
            title: String::new(),
            url: "javascript:bad".into(),
            pinned: true,
            group_id: None,
        });
        state.active_id = 77;
        state.next_id = 1;
        state.normalize();
        assert_eq!(state.tabs.len(), 3);
        assert_eq!(
            state
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<HashSet<_>>()
                .len(),
            3
        );
        assert!(state.tabs.iter().all(|tab| tab.id != 0));
        // Pinned tabs form the first section.
        assert!(state.tabs[0].pinned);
        assert_eq!(state.tabs[0].url, "about:blank");
        assert!(state.active().is_some());
        let id = state.open_tab("about:blank".into());
        assert_eq!(state.tabs.iter().filter(|tab| tab.id == id).count(), 1);
    }

    #[test]
    fn empty_state_and_id_overflow_are_repaired() {
        let mut state = BrowserState {
            tabs: Vec::new(),
            active_id: 0,
            bookmarks: Vec::new(),
            next_id: 0,
            groups: Vec::new(),
            closed: Vec::new(),
            next_group_id: 0,
        };
        state.normalize();
        assert!(state.active().is_some());
        state.next_id = MAX_TAB_ID;
        assert_eq!(state.open_tab("about:blank".into()), MAX_TAB_ID);
        let next = state.open_tab("about:blank".into());
        assert_ne!(next, 0);
        assert_ne!(next, state.tabs[0].id);
        state.tabs[0].id = u64::MAX;
        state.normalize();
        assert!(state.tabs.iter().all(|tab| tab.id <= MAX_TAB_ID));
    }

    #[test]
    fn bookmark_toggle_and_normalization_do_not_duplicate_entries() {
        let mut state = BrowserState::default();
        state.update_navigation(
            state.active_id,
            "https://example.com".into(),
            Some("Example".into()),
        );
        assert!(state.toggle_bookmark());
        assert!(state.active_is_bookmarked());
        state.bookmarks.push(Bookmark {
            title: "Other".into(),
            url: "https://example.com/".into(),
        });
        state.bookmarks.push(Bookmark {
            title: "Unsafe".into(),
            url: "file:///C:/secret".into(),
        });
        state.normalize();
        assert_eq!(state.bookmarks.len(), 1);
        assert_eq!(state.bookmarks[0].title, "Example");
        assert!(!state.toggle_bookmark());
        assert!(state.bookmarks.is_empty());
    }

    #[test]
    fn encoded_searches_and_urls_cannot_exceed_navigation_limits() {
        // Input fits the byte limit, but URL percent encoding expands it.
        assert!(normalize_input(&"한".repeat(1000)).is_err());
        assert!(normalize_input(&format!("https://example.com/{}", "한".repeat(1000))).is_err());
        let result = normalize_input(&"한".repeat(100)).unwrap();
        assert!(result.len() <= MAX_URL_BYTES);
        let mut state = BrowserState::default();
        let id = state.open_tab(result.clone());
        assert_eq!(state.active().unwrap().url, result);
        state.update_navigation(id, "javascript:alert(1)".into(), Some("ignored".into()));
        assert_eq!(state.active().unwrap().url, result);
    }

    #[test]
    fn session_arrays_are_bounded_during_deserialization() {
        let mut state = BrowserState::default();
        state.tabs = vec![state.tabs[0].clone(); MAX_SESSION_TABS];
        let encoded = serde_json::to_vec(&state).unwrap();
        assert!(serde_json::from_slice::<BrowserState>(&encoded).is_ok());
        state.tabs.push(state.tabs[0].clone());
        assert!(
            serde_json::from_slice::<BrowserState>(&serde_json::to_vec(&state).unwrap()).is_err()
        );
        state.tabs.truncate(1);
        state.bookmarks = vec![
            Bookmark {
                title: "x".into(),
                url: "https://example.com/".into()
            };
            MAX_SESSION_BOOKMARKS
        ];
        assert!(
            serde_json::from_slice::<BrowserState>(&serde_json::to_vec(&state).unwrap()).is_ok()
        );
        state.bookmarks.push(state.bookmarks[0].clone());
        assert!(
            serde_json::from_slice::<BrowserState>(&serde_json::to_vec(&state).unwrap()).is_err()
        );
    }

    #[test]
    fn normalization_is_idempotent_at_the_safe_integer_boundary() {
        let mut state = BrowserState::default();
        state.tabs[0].id = MAX_TAB_ID;
        state.tabs.push(Tab {
            id: MAX_TAB_ID,
            title: "duplicate".into(),
            url: "about:blank".into(),
            pinned: true,
            group_id: None,
        });
        state.tabs.push(Tab {
            id: u64::MAX,
            title: "unsafe integer".into(),
            url: "about:blank".into(),
            pinned: false,
            group_id: None,
        });
        state.next_id = u64::MAX;
        state.active_id = MAX_TAB_ID;
        state.normalize();
        let once = serde_json::to_vec(&state).unwrap();
        state.normalize();
        assert_eq!(serde_json::to_vec(&state).unwrap(), once);
        assert_eq!(state.active_id, MAX_TAB_ID);
        assert_eq!(
            state
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<HashSet<_>>()
                .len(),
            3
        );
        assert!(state
            .tabs
            .iter()
            .all(|tab| (1..=MAX_TAB_ID).contains(&tab.id)));
    }

    // ---- 0.8 tab model: groups, closed tabs, move, duplicate ----

    /// `n` tabs with IDs 1..=n and URLs https://t{id}.example/ ; tab 1 is active.
    fn many(n: usize) -> BrowserState {
        let mut state = BrowserState::default();
        state.tabs[0].url = "https://t1.example/".into();
        state.tabs[0].title = "https://t1.example/".into();
        for i in 2..=n {
            state.open_background_tab(format!("https://t{i}.example/"));
        }
        state
    }

    fn ids(state: &BrowserState) -> Vec<u64> {
        state.tabs.iter().map(|tab| tab.id).collect()
    }

    fn snapshot(state: &BrowserState) -> String {
        serde_json::to_string(state).unwrap()
    }

    fn check(state: &BrowserState) {
        let pinned = state.tabs.iter().take_while(|tab| tab.pinned).count();
        assert!(state.tabs[pinned..].iter().all(|tab| !tab.pinned));
        assert!(state
            .tabs
            .iter()
            .filter(|tab| tab.pinned)
            .all(|tab| tab.group_id.is_none()));
        for group in &state.groups {
            let at: Vec<usize> = state
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| tab.group_id == Some(group.id))
                .map(|(index, _)| index)
                .collect();
            assert!(!at.is_empty(), "empty group {}", group.id);
            assert_eq!(at.last().unwrap() - at.first().unwrap() + 1, at.len());
            assert!(group.title.chars().count() <= 64);
        }
        for tab in &state.tabs {
            if let Some(id) = tab.group_id {
                assert!(state.groups.iter().any(|group| group.id == id));
            }
        }
        let active = state.active().expect("active tab exists");
        if let Some(id) = active.group_id {
            assert!(
                !state
                    .groups
                    .iter()
                    .find(|group| group.id == id)
                    .unwrap()
                    .collapsed
            );
        }
        assert!(state.closed.len() <= MAX_CLOSED_TABS);
        assert!(state.tabs.len() <= MAX_SESSION_TABS);
    }

    fn url_of(state: &BrowserState, id: u64) -> String {
        state
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .unwrap()
            .url
            .clone()
    }

    fn group_of(state: &BrowserState, id: u64) -> Option<u64> {
        state.tabs.iter().find(|tab| tab.id == id).unwrap().group_id
    }

    #[test]
    fn version_07_session_loads_and_new_fields_round_trip() {
        let old = r#"{"tabs":[{"id":1,"title":"a","url":"https://a.example/"},
            {"id":2,"title":"b","url":"https://b.example/","pinned":true}],
            "active_id":1,"bookmarks":[],"next_id":3}"#;
        let mut state: BrowserState = serde_json::from_str(old).unwrap();
        assert!(state.groups.is_empty() && state.closed.is_empty());
        assert!(state.tabs.iter().all(|tab| tab.group_id.is_none()));
        state.normalize();
        check(&state);
        assert!(state.tabs[0].pinned);
        assert_eq!(state.next_group_id, 1);

        let mut state = many(4);
        let group = state
            .create_group(&[2, 3], "  묶음  ", GroupColor::Purple)
            .unwrap();
        state.close_tab_at(4, 42);
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"color\":\"purple\""));
        let back: BrowserState = serde_json::from_str(&json).unwrap();
        assert_eq!(snapshot(&back), json);
        assert_eq!(back.groups[0].id, group);
        assert_eq!(back.groups[0].title, "묶음");
        assert_eq!(back.closed[0].closed_at_ms, 42);
        for (color, text) in [
            (GroupColor::Grey, "grey"),
            (GroupColor::Blue, "blue"),
            (GroupColor::Red, "red"),
            (GroupColor::Yellow, "yellow"),
            (GroupColor::Green, "green"),
            (GroupColor::Pink, "pink"),
            (GroupColor::Purple, "purple"),
            (GroupColor::Cyan, "cyan"),
        ] {
            assert_eq!(
                serde_json::to_string(&color).unwrap(),
                format!("\"{text}\"")
            );
        }
    }

    #[test]
    fn group_and_closed_arrays_are_bounded_during_deserialization() {
        let group = TabGroup {
            id: 1,
            title: String::new(),
            color: GroupColor::Blue,
            collapsed: false,
        };
        let closed = ClosedTab {
            title: "t".into(),
            url: "https://a.example/".into(),
            pinned: false,
            index: 0,
            group_id: None,
            closed_at_ms: 1,
        };
        let mut state = BrowserState {
            groups: vec![group; MAX_TAB_GROUPS],
            closed: vec![closed; MAX_CLOSED_TABS],
            ..BrowserState::default()
        };
        assert!(serde_json::from_str::<BrowserState>(&snapshot(&state)).is_ok());
        state.groups.push(state.groups[0].clone());
        assert!(serde_json::from_str::<BrowserState>(&snapshot(&state)).is_err());
        state.groups.pop();
        state.closed.push(state.closed[0].clone());
        assert!(serde_json::from_str::<BrowserState>(&snapshot(&state)).is_err());
    }

    #[test]
    fn create_group_gathers_tabs_at_the_first_tab_and_validates() {
        let mut state = many(5);
        let before = snapshot(&state);
        assert!(state.create_group(&[], "x", GroupColor::Red).is_err());
        assert!(state.create_group(&[2, 99], "x", GroupColor::Red).is_err());
        assert_eq!(snapshot(&state), before);

        let group = state
            .create_group(&[4, 2], "Work", GroupColor::Green)
            .unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 4, 3, 5]);
        assert_eq!(group_of(&state, 2), Some(group));
        assert_eq!(group_of(&state, 4), Some(group));
        assert_eq!(group_of(&state, 3), None);
        assert_eq!(state.groups[0].color, GroupColor::Green);
        assert!(!state.groups[0].collapsed);

        // A tab already grouped moves to the new group; the emptied group disappears.
        let other = state
            .create_group(&[2, 4], "Again", GroupColor::Cyan)
            .unwrap();
        assert_ne!(other, group);
        assert_eq!(state.groups.len(), 1);
        check(&state);
    }

    #[test]
    fn pinned_tabs_cannot_be_grouped() {
        let mut state = many(4);
        state.set_pinned(1, true).unwrap();
        check(&state);
        let before = snapshot(&state);
        assert!(state.create_group(&[1, 2], "x", GroupColor::Red).is_err());
        assert!(state.create_group(&[1], "x", GroupColor::Red).is_err());
        assert_eq!(snapshot(&state), before);
        // Pinning a grouped tab removes it from the group.
        let group = state.create_group(&[2, 3], "x", GroupColor::Red).unwrap();
        state.set_pinned(2, true).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 3, 4]);
        assert_eq!(group_of(&state, 2), None);
        assert_eq!(group_of(&state, 3), Some(group));
        state.set_pinned(2, false).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 3, 4]);
        assert!(!state.tabs[1].pinned);
    }

    #[test]
    fn group_titles_are_trimmed_capped_and_may_be_empty() {
        let mut state = many(3);
        let long = format!("  {}  ", "한".repeat(100));
        let group = state.create_group(&[1], &long, GroupColor::Blue).unwrap();
        assert_eq!(state.groups[0].title, "한".repeat(64));
        assert_eq!(state.groups[0].title.chars().count(), 64);
        state.rename_group(group, "   ").unwrap();
        assert_eq!(state.groups[0].title, "");
        state
            .rename_group(group, &format!(" {} ", "a".repeat(65)))
            .unwrap();
        assert_eq!(state.groups[0].title, "a".repeat(64));
        state.rename_group(group, "  이름  ").unwrap();
        assert_eq!(state.groups[0].title, "이름");
        state.set_group_color(group, GroupColor::Pink).unwrap();
        assert_eq!(state.groups[0].color, GroupColor::Pink);
        let before = snapshot(&state);
        assert!(state.rename_group(999, "x").is_err());
        assert!(state.set_group_color(999, GroupColor::Red).is_err());
        assert!(state.toggle_group_collapsed(999).is_err());
        assert!(state.ungroup(999).is_err());
        assert!(state.close_group(999, 1).is_err());
        assert_eq!(snapshot(&state), before);
    }

    #[test]
    fn at_most_32_groups_and_group_ids_are_not_reused() {
        let mut state = many(MAX_SESSION_TABS);
        for id in 1..=MAX_TAB_GROUPS as u64 {
            state.create_group(&[id], "g", GroupColor::Grey).unwrap();
        }
        check(&state);
        let before = snapshot(&state);
        assert!(state.create_group(&[1], "x", GroupColor::Red).is_err());
        assert_eq!(snapshot(&state), before);

        let mut state = many(3);
        let first = state.create_group(&[1], "a", GroupColor::Grey).unwrap();
        state.ungroup(first).unwrap();
        let second = state.create_group(&[1], "a", GroupColor::Grey).unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn move_tab_group_boundary_rules() {
        let grouped = || {
            let mut state = many(6);
            let group = state
                .create_group(&[2, 3, 4], "g", GroupColor::Blue)
                .unwrap();
            (state, group)
        };
        // Into the middle of a group joins it.
        let (mut state, group) = grouped();
        state.move_tab(5, Some(3)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 5, 3, 4, 6]);
        assert_eq!(group_of(&state, 5), Some(group));
        // At the group's start edge it does not.
        let (mut state, group) = grouped();
        state.move_tab(5, Some(2)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 5, 2, 3, 4, 6]);
        assert_eq!(group_of(&state, 5), None);
        assert_eq!(group_of(&state, 2), Some(group));
        // At the group's end edge it does not.
        let (mut state, _) = grouped();
        state.move_tab(1, Some(5)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![2, 3, 4, 1, 5, 6]);
        assert_eq!(group_of(&state, 1), None);
        // Moving a grouped tab out of the group leaves it.
        let (mut state, group) = grouped();
        state.move_tab(3, Some(6)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 4, 5, 3, 6]);
        assert_eq!(group_of(&state, 3), None);
        assert_eq!(group_of(&state, 2), Some(group));
        assert_eq!(group_of(&state, 4), Some(group));
        // Moving inside the group keeps membership; a no-op drop keeps it too.
        let (mut state, group) = grouped();
        state.move_tab(2, Some(4)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 3, 2, 4, 5, 6]);
        assert_eq!(group_of(&state, 2), Some(group));
        state.move_tab(3, Some(2)).unwrap();
        assert_eq!(ids(&state), vec![1, 3, 2, 4, 5, 6]);
        assert_eq!(group_of(&state, 3), Some(group));
        // The last member leaving removes the group.
        let mut state = many(4);
        state.create_group(&[2], "one", GroupColor::Red).unwrap();
        state.move_tab(2, None).unwrap();
        check(&state);
        assert!(state.groups.is_empty());
        assert_eq!(ids(&state), vec![1, 3, 4, 2]);
        // Move to the end / unknown IDs.
        let before = snapshot(&state);
        assert!(state.move_tab(99, None).is_err());
        assert!(state.move_tab(1, Some(99)).is_err());
        assert_eq!(snapshot(&state), before);
        state.move_tab(1, Some(1)).unwrap();
        assert_eq!(snapshot(&state), before);
    }

    #[test]
    fn move_tab_respects_the_pinned_section() {
        let mut state = many(5);
        state.set_pinned(1, true).unwrap();
        state.set_pinned(2, true).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 3, 4, 5]);
        // A regular tab dropped into the pinned section lands at the start of the regular one.
        state.move_tab(5, Some(1)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 5, 3, 4]);
        // A pinned tab dropped past the section ends at the pinned section's end.
        state.move_tab(1, None).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![2, 1, 5, 3, 4]);
        state.move_tab(2, Some(4)).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 5, 3, 4]);
        state.move_tab(4, Some(1)).unwrap();
        assert_eq!(ids(&state), vec![1, 2, 4, 5, 3]);
        // Unpinning goes to the first regular slot.
        state.set_pinned(2, false).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 4, 5, 3]);
        assert_eq!(state.tabs.iter().filter(|tab| tab.pinned).count(), 1);
    }

    #[test]
    fn closing_records_tabs_and_restore_reopens_them_in_place() {
        let mut state = many(5);
        state.activate(3);
        assert_eq!(state.close_tab_at(3, 100), Some(4));
        check(&state);
        assert_eq!(state.closed.len(), 1);
        let record = &state.closed[0];
        assert_eq!(
            (
                record.index,
                record.closed_at_ms,
                record.pinned,
                record.group_id
            ),
            (2, 100, false, None)
        );
        assert_eq!(record.url, "https://t3.example/");
        let restored = state.restore_closed().unwrap().unwrap();
        check(&state);
        assert!(state.closed.is_empty());
        assert_eq!(state.active_id, restored);
        assert_eq!(state.tabs[2].id, restored);
        assert_eq!(url_of(&state, restored), "https://t3.example/");
        assert_ne!(restored, 3, "restored tabs get a fresh ID");

        // Closing the last active tab activates the previous one.
        let last = state.tabs.last().unwrap().id;
        state.activate(last);
        let previous = state.tabs[state.tabs.len() - 2].id;
        assert_eq!(state.close_tab_at(last, 5), Some(previous));

        // Inactive tabs keep the active one.
        let active = state.active_id;
        let other = state.tabs[0].id;
        assert_ne!(other, active);
        assert_eq!(state.close_tab_at(other, 6), Some(active));
    }

    #[test]
    fn blank_tabs_are_not_recorded_and_empty_restore_returns_none() {
        let mut state = BrowserState::default();
        let blank = state.active_id;
        let replacement = state.close_tab_at(blank, 1).unwrap();
        assert_ne!(replacement, blank);
        assert!(state.closed.is_empty());
        assert_eq!(state.restore_closed(), Ok(None));
        check(&state);
        // A page tab is recorded even when it is the last one.
        state.update_navigation(replacement, "https://x.example/".into(), Some("X".into()));
        state.close_tab_at(replacement, 2);
        assert_eq!(state.closed.len(), 1);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.active().unwrap().url, "about:blank");
    }

    #[test]
    fn closed_list_keeps_the_ten_most_recent() {
        let mut state = many(14);
        for index in 0..12u64 {
            let id = state.tabs[1].id;
            state.close_tab_at(id, index);
            check(&state);
        }
        assert_eq!(state.closed.len(), MAX_CLOSED_TABS);
        assert_eq!(state.closed.first().unwrap().closed_at_ms, 2);
        assert_eq!(state.closed.last().unwrap().closed_at_ms, 11);
        // Most recent first when restoring.
        state.restore_closed().unwrap();
        assert_eq!(state.closed.len(), 9);
        assert_eq!(state.closed.last().unwrap().closed_at_ms, 10);
    }

    #[test]
    fn restore_brings_back_pinned_and_group_state() {
        // Pinned.
        let mut state = many(4);
        state.set_pinned(1, true).unwrap();
        state.set_pinned(2, true).unwrap();
        state.close_tab_at(2, 1);
        state.close_tab_at(1, 2);
        state.restore_closed().unwrap();
        state.restore_closed().unwrap();
        check(&state);
        assert_eq!(state.tabs.iter().filter(|tab| tab.pinned).count(), 2);
        assert_eq!(url_of(&state, state.tabs[0].id), "https://t1.example/");
        assert_eq!(url_of(&state, state.tabs[1].id), "https://t2.example/");

        // Group still present: rejoin at the recorded index.
        let mut state = many(5);
        let group = state
            .create_group(&[2, 3, 4], "g", GroupColor::Red)
            .unwrap();
        state.close_tab_at(3, 1);
        assert_eq!(ids(&state), vec![1, 2, 4, 5]);
        state.restore_closed().unwrap();
        check(&state);
        let at = state.tabs[2].clone();
        assert_eq!(at.url, "https://t3.example/");
        assert_eq!(at.group_id, Some(group));
        assert!(!state.groups[0].collapsed);

        // Group deleted meanwhile (ungroup): restored without a group.
        let mut state = many(5);
        let group = state.create_group(&[2, 3], "g", GroupColor::Red).unwrap();
        state.close_tab_at(3, 1);
        state.ungroup(group).unwrap();
        state.restore_closed().unwrap();
        check(&state);
        assert_eq!(state.tabs[2].url, "https://t3.example/");
        assert_eq!(state.tabs[2].group_id, None);
    }

    #[test]
    fn restore_inside_a_group_for_an_ungrouped_record_lands_after_the_group() {
        let mut state = many(5);
        state.close_tab_at(4, 1); // ungrouped record at index 3
        state.create_group(&[2, 3], "g", GroupColor::Red).unwrap();
        state.create_group(&[5], "h", GroupColor::Blue).unwrap();
        // Tabs now [1, 2, 3, 5]; index 3 is the boundary before group h: fine.
        state.restore_closed().unwrap();
        check(&state);
        // Place a record at index 2, which is strictly inside group g.
        let mut state = many(5);
        state
            .create_group(&[2, 3, 4], "g", GroupColor::Red)
            .unwrap();
        state.close_tab_at(1, 1);
        state.closed[0].index = 2;
        state.restore_closed().unwrap();
        check(&state);
        assert_eq!(state.tabs[3].url, "https://t1.example/");
        assert_eq!(state.tabs[3].group_id, None);
    }

    #[test]
    fn restore_and_duplicate_fail_at_the_tab_limit_without_changes() {
        let mut state = many(MAX_SESSION_TABS);
        state.closed.push(ClosedTab {
            title: "c".into(),
            url: "https://c.example/".into(),
            pinned: false,
            index: 0,
            group_id: None,
            closed_at_ms: 1,
        });
        let before = snapshot(&state);
        let error = state.restore_closed().unwrap_err();
        assert!(error.contains("32"), "{error}");
        assert!(state.duplicate_tab(1).is_err());
        assert_eq!(snapshot(&state), before);
        assert_eq!(state.closed.len(), 1);
        state.close_tab_at(1, 9);
        assert!(state.restore_closed().unwrap().is_some());
        check(&state);
    }

    #[test]
    fn duplicate_goes_right_after_the_original_in_the_same_group() {
        let mut state = many(4);
        let group = state.create_group(&[2, 3], "g", GroupColor::Red).unwrap();
        state.tabs[1].title = "Two".into();
        let copy = state.duplicate_tab(2).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, copy, 3, 4]);
        let tab = &state.tabs[2];
        assert_eq!(
            (tab.title.as_str(), tab.url.as_str()),
            ("Two", "https://t2.example/")
        );
        assert_eq!(tab.group_id, Some(group));
        assert!(!tab.pinned);
        assert_eq!(state.active_id, copy);

        // The copy of a pinned tab is a regular tab at the start of the regular section.
        let mut state = many(3);
        state.set_pinned(1, true).unwrap();
        let copy = state.duplicate_tab(1).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, copy, 2, 3]);
        assert!(!state.tabs[1].pinned);
        assert!(state.tabs[0].pinned);

        let before = snapshot(&state);
        assert!(state.duplicate_tab(99).is_err());
        assert_eq!(snapshot(&state), before);
    }

    #[test]
    fn close_group_records_every_tab_and_restores_in_order() {
        let mut state = many(6);
        state
            .create_group(&[2, 3, 4], "g", GroupColor::Red)
            .unwrap();
        state.activate(3);
        let active = state.close_group(state.groups[0].id, 7).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 5, 6]);
        assert_eq!(active, 5);
        assert_eq!(state.active_id, 5);
        assert!(state.groups.is_empty());
        assert_eq!(state.closed.len(), 3);
        assert!(state.closed.iter().all(|closed| closed.closed_at_ms == 7));
        for _ in 0..3 {
            state.restore_closed().unwrap();
            check(&state);
        }
        let urls: Vec<String> = state.tabs.iter().map(|tab| tab.url.clone()).collect();
        assert_eq!(
            urls,
            ["t1", "t2", "t3", "t4", "t5", "t6"].map(|name| format!("https://{name}.example/"))
        );

        // Closing a group that holds every tab opens a blank tab.
        let mut state = many(2);
        let group = state
            .create_group(&[1, 2], "all", GroupColor::Cyan)
            .unwrap();
        state.close_group(group, 1).unwrap();
        check(&state);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.tabs[0].url, "about:blank");
        assert_eq!(state.closed.len(), 2);

        // An inactive group keeps the active tab.
        let mut state = many(4);
        let group = state.create_group(&[3, 4], "g", GroupColor::Red).unwrap();
        state.activate(2);
        state.close_group(group, 1).unwrap();
        assert_eq!(state.active_id, 2);
    }

    #[test]
    fn collapsed_groups_expand_when_the_active_tab_enters_them() {
        let mut state = many(5);
        let group = state.create_group(&[2, 3], "g", GroupColor::Red).unwrap();
        state.activate(1);
        assert_eq!(state.toggle_group_collapsed(group), Ok(true));
        assert!(state.groups[0].collapsed);
        assert!(state.activate(3));
        assert!(!state.groups[0].collapsed);
        check(&state);
        // The group holding the active tab cannot be collapsed.
        assert_eq!(state.toggle_group_collapsed(group), Ok(false));
        state.activate(5);
        assert_eq!(state.toggle_group_collapsed(group), Ok(true));
        assert_eq!(state.toggle_group_collapsed(group), Ok(false));
        state.toggle_group_collapsed(group).unwrap();
        // Restoring a tab into a collapsed group, and moving into it, expand it.
        state.close_tab_at(2, 1);
        assert!(state.groups[0].collapsed);
        state.restore_closed().unwrap();
        assert!(!state.groups[0].collapsed);
        check(&state);
        state.activate(5);
        state.toggle_group_collapsed(group).unwrap();
        state.activate(1);
        state.move_tab(1, Some(state.tabs[2].id)).unwrap();
        check(&state);
        assert_eq!(group_of(&state, 1), Some(group));
        assert!(!state.groups[0].collapsed);
    }

    #[test]
    fn ungroup_keeps_tabs_in_place() {
        let mut state = many(4);
        let group = state.create_group(&[2, 3], "g", GroupColor::Red).unwrap();
        state.ungroup(group).unwrap();
        check(&state);
        assert_eq!(ids(&state), vec![1, 2, 3, 4]);
        assert!(state.groups.is_empty());
        assert!(state.tabs.iter().all(|tab| tab.group_id.is_none()));
    }

    #[test]
    fn normalize_repairs_group_invariants_and_is_idempotent() {
        let tab = |id: u64, pinned: bool, group_id: Option<u64>| Tab {
            id,
            title: format!("t{id}"),
            url: format!("https://t{id}.example/"),
            pinned,
            group_id,
        };
        let group = |id: u64, collapsed: bool| TabGroup {
            id,
            title: format!("  g{id}  "),
            color: GroupColor::Yellow,
            collapsed,
        };
        let mut state = BrowserState {
            tabs: vec![
                tab(1, false, Some(9)), // dangling group
                tab(2, false, Some(1)), // first tab of group 1
                tab(3, false, None),
                tab(4, true, Some(1)),  // pinned tabs are never grouped
                tab(5, false, Some(1)), // scattered group member
                tab(6, false, Some(2)),
                tab(7, false, None),
                tab(8, false, Some(2)),
            ],
            active_id: 5,
            bookmarks: Vec::new(),
            next_id: 9,
            groups: vec![
                group(1, true),
                group(2, false),
                group(3, false),
                group(1, false),
            ],
            closed: Vec::new(),
            next_group_id: 0,
        };
        for index in 0..12 {
            state.closed.push(ClosedTab {
                title: String::new(),
                url: format!("https://c{index}.example/"),
                pinned: index == 0,
                index,
                group_id: Some(1),
                closed_at_ms: index as u64,
            });
        }
        state.closed.push(ClosedTab {
            title: "bad".into(),
            url: "javascript:x".into(),
            pinned: false,
            index: 0,
            group_id: None,
            closed_at_ms: 0,
        });
        state.normalize();
        check(&state);
        assert_eq!(ids(&state), vec![4, 1, 2, 5, 3, 6, 8, 7]);
        assert_eq!(group_of(&state, 4), None);
        assert_eq!(group_of(&state, 1), None);
        assert_eq!(
            state.groups.iter().map(|g| g.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(state.groups[0].title, "g1");
        // The active tab is in group 1, so it was expanded.
        assert!(!state.groups[0].collapsed);
        assert!(
            state.next_group_id >= 1 && !state.groups.iter().any(|g| g.id == state.next_group_id)
        );
        assert_eq!(state.closed.len(), MAX_CLOSED_TABS);
        assert!(state.closed.iter().all(|closed| !closed.title.is_empty()));
        assert!(state
            .closed
            .iter()
            .all(|closed| closed.url.starts_with("https://")));
        let once = snapshot(&state);
        state.normalize();
        assert_eq!(snapshot(&state), once);
    }
}
