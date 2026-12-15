//! The MCP client as the agent runtime sees it (docs/CEF_R6_MCP_TOOLS.md,
//! 3.2): [`McpHost`] over [`McpHandle`].
//!
//! The runtime asks from the threads of its runs, so nothing here uses the
//! owner thread of the core. The connections belong to the conversation: one
//! [`McpSession`] for every (conversation, server) pair, made at the first
//! call and closed when the conversation is deleted or the application ends.

use crate::agent_rt::{
    McpCall, McpCallError, McpCallResult, McpCatalog, McpHost, McpItem, McpServer, McpToolInfo,
};
use crate::mcp_client::{
    Call, CallError, CallItem, CallOutput, Catalog, CatalogServer, McpHandle, McpSession,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) struct ShellMcp {
    handle: McpHandle,
    /// `(conversation id, server name)`. Never held while a call runs.
    sessions: Mutex<HashMap<(String, String), Arc<McpSession>>>,
}

impl ShellMcp {
    pub(crate) fn new(handle: McpHandle) -> Self {
        Self {
            handle,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    fn table(&self) -> MutexGuard<'_, HashMap<(String, String), Arc<McpSession>>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The session of the pair, made when there is none. Nothing connects
    /// before its first call.
    fn session(&self, conversation_id: &str, server: &str) -> Arc<McpSession> {
        Arc::clone(
            self.table()
                .entry((conversation_id.to_owned(), server.to_owned()))
                .or_insert_with(|| Arc::new(self.handle.open_session(server))),
        )
    }

    /// Closes every connection of every conversation. The application is
    /// ending; the client's own shutdown ends them as well.
    pub(crate) fn close_all(&self) {
        let all: Vec<Arc<McpSession>> = self.table().values().cloned().collect();
        for session in &all {
            session.close();
        }
        self.table().clear();
    }
}

impl McpHost for ShellMcp {
    fn catalog(&self) -> McpCatalog {
        catalog(self.handle.catalog())
    }

    fn call(&self, request: &McpCall<'_>) -> Result<McpCallResult, McpCallError> {
        // A conversation that was deleted or a run that was stopped does not
        // open a connection again.
        if request.cancel.is_cancelled() {
            return Err(McpCallError::Cancelled);
        }
        let session = self.session(request.conversation_id, request.server);
        let cancelled = || request.cancel.is_cancelled();
        let call = Call {
            epoch: request.epoch,
            tool: request.tool,
            arguments: request.arguments,
            timeout: request.timeout,
            cancelled: &cancelled,
        };
        session.call(&call).map(result).map_err(error)
    }

    fn close_conversation(&self, conversation_id: &str) {
        // Closed first: a run thread may still hold the session, and its
        // call ends as cancelled.
        let closing: Vec<((String, String), Arc<McpSession>)> = self
            .table()
            .iter()
            .filter(|((conversation, _), _)| conversation == conversation_id)
            .map(|(key, session)| (key.clone(), Arc::clone(session)))
            .collect();
        for (_, session) in &closing {
            session.close();
        }
        let mut table = self.table();
        for (key, session) in closing {
            if table
                .get(&key)
                .is_some_and(|held| Arc::ptr_eq(held, &session))
            {
                table.remove(&key);
            }
        }
    }
}

fn catalog(catalog: Catalog) -> McpCatalog {
    McpCatalog {
        servers: catalog.servers.into_iter().map(server).collect(),
    }
}

fn server(server: CatalogServer) -> McpServer {
    McpServer {
        name: server.name,
        epoch: server.epoch,
        tools: server
            .tools
            .into_iter()
            .map(|tool| McpToolInfo {
                name: tool.name,
                title: tool.title,
                description: tool.description,
                input_schema: tool.input_schema,
            })
            .collect(),
    }
}

fn result(output: CallOutput) -> McpCallResult {
    McpCallResult {
        items: output.content.into_iter().map(item).collect(),
        structured_content: output.structured_content,
        is_error: output.is_error,
    }
}

fn item(item: CallItem) -> McpItem {
    McpItem {
        kind: item.kind,
        text: item.text,
        data: item.data,
        mime_type: item.mime_type,
        uri: item.uri,
        name: item.name,
        title: item.title,
    }
}

fn error(error: CallError) -> McpCallError {
    match error {
        CallError::Auth => McpCallError::Auth,
        CallError::Unreachable { reason } => McpCallError::Unreachable { reason },
        CallError::Start { reason, stderr } => McpCallError::Start { reason, stderr },
        CallError::Timeout => McpCallError::Timeout,
        CallError::Cancelled => McpCallError::Cancelled,
        CallError::Gone => McpCallError::Gone,
        CallError::Protocol(text) => McpCallError::Protocol(text),
    }
}
