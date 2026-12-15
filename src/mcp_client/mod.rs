//! Naru as an MCP client, using local host-managed storage and transport. Naru runtime specification
//! is the specification this module follows ("the specification" below) and
//! Naru runtime specification maps it to Naru. This stage covers the server
//! settings, the connection and the authentication; handing the tools to the
//! AI is a later stage.
//!
//! - [`model`]: a server's settings, their validation and the HTTPS rule.
//! - [`store`]: the servers and the tools they offered, on disk.
//! - [`credentials`]: the DPAPI-sealed OAuth credentials.
//! - [`oauth`]: discovery, client registration, PKCE, token requests.
//! - [`protocol`], [`stdio`], [`http`], [`sse`]: the MCP exchange and its two
//!   transports.
//! - [`connection`]: the status of a connection and what an inspection is.
//! - [`callback`]: the loopback page an authorization comes back to.
//! - [`manager`]: everything above behind the commands of the shell core.
//!   The work runs on threads of its own; the owner thread never waits.
//! - [`session`]: the connection a conversation keeps to a server, and the
//!   calls of its tools (`docs/CEF_R6_MCP_TOOLS.md`).

#[cfg(windows)]
mod callback;
#[cfg(windows)]
mod connection;
#[cfg(windows)]
mod credentials;
#[cfg(windows)]
mod http;
#[cfg(windows)]
mod manager;
#[cfg(windows)]
mod model;
#[cfg(windows)]
mod net;
#[cfg(windows)]
mod oauth;
#[cfg(windows)]
mod protocol;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod sse;
#[cfg(windows)]
mod stdio;
#[cfg(windows)]
mod store;
pub mod zeroize;
#[cfg(all(test, windows))]
pub(crate) mod test_support;

#[cfg(windows)]
pub use callback::{CALLBACK_PATH, CALLBACK_PORT};
#[cfg(windows)]
pub use connection::{AuthStatus, Connection, Limits, Status};
#[cfg(windows)]
pub use manager::{Config, Mcp, McpEvent, McpHandle, McpSink, McpUi, ServerUi, Started};
#[cfg(windows)]
pub use model::{Secret, ServerInput, MAX_CLIENT_SECRET_CHARS, MAX_NAME_CHARS};
#[cfg(windows)]
pub use protocol::{PROTOCOL_VERSION, SUPPORTED_VERSIONS};
#[cfg(windows)]
pub use session::{Call, CallError, CallItem, CallOutput, Catalog, CatalogServer, McpSession};
pub use zeroize::{constant_time_eq, wipe_slice, SecretBytes, SecretRedactor, SecretString};

#[cfg(windows)]
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::time::{SystemTime, UNIX_EPOCH};

/// A tool as a server described it. The input schema is kept whole.
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: serde_json::Value,
}

/// Why a connection did not work, as the status of a server tells them
/// apart (the specification, 4.2).
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// The server wants an authorization: HTTP 401 or 403, or an OAuth
    /// procedure that can only go on with the user.
    AuthRequired,
    Timeout,
    /// Nothing answered at the address.
    Network,
    /// The command of a stdio server did not start or left before it
    /// answered.
    StdioStart,
    Cancelled,
    /// The server answered a request with a JSON-RPC error: the connection
    /// itself is fine.
    Refused,
    Other,
}

/// A failed connection. `text` is ready to show: it never holds an address
/// or a secret value.
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub kind: FailureKind,
    pub text: String,
    /// The end of the standard error output of a stdio server.
    pub stderr: String,
    /// Set when a non-idempotent request (`tools/call`) lost its transport
    /// before an authoritative answer arrived, so side effects are unknown.
    pub unknown_effect: bool,
}

#[cfg(windows)]
impl Failure {
    pub(crate) fn new(kind: FailureKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            stderr: String::new(),
            unknown_effect: false,
        }
    }

    pub(crate) fn other(text: impl Into<String>) -> Self {
        Self::new(FailureKind::Other, text)
    }

    /// A non-idempotent operation (`tools/call`) lost its transport before an
    /// authoritative response arrived, so its side effects are unknown and it
    /// must never be automatically re-executed.
    pub(crate) fn unknown_effect(text: impl Into<String>) -> Self {
        Self {
            unknown_effect: true,
            ..Self::new(FailureKind::Other, text)
        }
    }

    pub(crate) fn with_unknown_effect(mut self) -> Self {
        self.unknown_effect = true;
        self
    }

    pub(crate) fn timeout() -> Self {
        Self::new(FailureKind::Timeout, "연결 시간이 초과되었습니다.")
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(FailureKind::Cancelled, "작업을 취소했습니다.")
    }
}

#[cfg(windows)]
pub(crate) fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
