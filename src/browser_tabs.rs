//! Browser tab identities and snapshots shared by the shell and host adapters.

/// Stable engine id of a tab. CEF: the browser identifier, never reused while
/// the process lives. It is also `browser_agent::TabState::webview_instance`.
pub type TabId = u64;

/// One tab as the engine sees it when the host captures the tab list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineTab {
    pub tab_id: TabId,
    /// Committed main-frame URL (not the pending one).
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// Main-frame document identity. CEF: the CDP `loaderId` of the current
    /// main-frame document. Unchanged by same-document (fragment) navigation.
    pub loader_id: Option<String>,
    /// Increases by one each time `loader_id` changes on this tab, starting at 1.
    /// Fills `browser_agent::TabState::document_epoch`.
    pub document_epoch: u64,
    /// HTTP status of the committed main-frame document, when known.
    pub http_status: Option<u16>,
}

/// The tab list and active tab captured together by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabsSnapshot {
    /// All page tabs in all windows, including extension and internal pages;
    /// the core filters by URL policy.
    pub tabs: Vec<EngineTab>,
    /// The tab the user is looking at: the visible tab of the most recently
    /// focused browser window. `None` when it cannot be determined.
    pub active: Option<TabId>,
}
