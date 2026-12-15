//! The agent runtime that follows the local host loop: session folder,
//! transcript rows, tool registry, permission evaluator, system prompt
//! assembler and provider adapters. Contract: docs/CEF_R2_AGENT_RUNTIME.md.
//!
//! This module knows nothing about CEF, the extension or `shell_core`. It
//! meets the outside through the calls of [`Runtime`], the event sink, the
//! provider trait and what is handed in for the clock, identifiers and the
//! folders of the Windows user.

pub mod attachments;
mod branch;
pub mod browser;
pub mod clock;
pub mod context;
pub(crate) mod dream;
mod edit;
mod episodic;
pub mod events;
mod feedback;
mod fork_self;
pub mod gate;
pub mod model_options;
pub mod paths;
pub mod pdf;
pub mod permission;
pub mod prompt;
pub mod provider;
mod runloop;
pub mod runtime;
pub mod session;
pub mod settings;
mod side_chat;
mod skills;
pub mod tools;
pub mod transcript;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

pub use attachments::{AttachmentError, AttachmentInput};
pub use events::{Event, EventKind, EventSink};
pub use model_options::{Declared, OptionsPatch, ThinkingLevel};
pub use runtime::{
    resolve_session_file, Accepted, BranchError, BranchRequest, Command, EditError, EditedMessage,
    MessageInput, NewSession, RetryPolicy, RowsPage, Runtime, RuntimeError, RuntimeOptions,
    SessionInfo, SessionOverview, SessionSettings, SessionSummary, SessionUse, Waiting,
};
pub use session::{ModelRef, PermissionMode, SessionStatus, SuspensionKind};
pub use settings::{FollowUpBehavior, SettingsError, SettingsPatch, SettingsView, ToolRule};
pub use tools::mcp::{
    McpCall, McpCallError, McpCallResult, McpCatalog, McpHost, McpItem, McpServer, McpToolInfo,
};
pub use tools::{
    clean_text as history_clean_text, clean_title as history_clean_title, host_matches,
    HistoryError, HistoryHit, HistoryHost, HistoryQuery, HISTORY_MAX_LIMIT, HISTORY_MAX_QUERIES,
};
pub use tools::{Notice, NoticeHost, NoticeOutcome};
pub use transcript::MessageNote;
