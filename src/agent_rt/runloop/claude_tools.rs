//! Keep the native MCP request open while its particular R2/S2 approval card is visible,
//! enforcing 2-stage live revalidation, 180s approval leases, and a 2-phase pre-exec
//! idempotency journal so mutating browser/REPL calls are never re-executed on crash recovery.
use super::super::provider::Completion;
use super::*;

const RECEIPT: &str = "naru_scoped_browser";

/// A restored process no longer holds the native request that asked the question.
/// Record the user's denial, the pre-exec termination, or the post-commit `Effect::Unknown`
/// notice without ever re-executing the browser tool, then let plain chat summarize it.
pub(super) fn finish_lost_call(
    run: &Run,
    calls: &[ToolCall],
    saved: Option<&Suspension>,
) -> Option<Result<(), Fatal>> {
    let (last_row, pending_call_ids) = {
        let state = run.state();
        let last = state.last_assistant_row_id()?;
        let row = state.rows.iter().rev().find(|row| row.id == last)?;
        let is_claude_receipt = matches!(
            &row.row,
            Row::Assistant(a)
                if a.provider == super::super::provider::CLAUDE_CLI_ID
                    && a.provider_data.as_ref().is_some_and(|data| data[RECEIPT] == true)
        );
        if !is_claude_receipt {
            return None;
        }
        let pending_ids: HashSet<String> =
            session::load_pending_executions(run.dir(), &state.record)
                .into_iter()
                .map(|p| p.call_id)
                .collect();
        (last, pending_ids)
    };
    let results = ResultWriter::new(run, calls);
    for (i, call) in calls.iter().enumerate() {
        let denied = saved.is_some_and(|s| {
            s.tool_call_id == call.id
                && s.response
                    .as_ref()
                    .is_some_and(|r| matches!(r["verdict"].as_str(), Some("deny" | "cancel")))
        });
        let phase2_committed = pending_call_ids.contains(call.id.as_str());
        let text = if denied {
            "사용자가 이 도구 요청을 거절했습니다."
        } else if phase2_committed {
            "원래 Claude 연결이 종료되어 도구 반영 여부를 확인할 수 없습니다(Effect::Unknown). 중복 부작용 방지를 위해 재실행하지 않았습니다."
        } else {
            "원래 Claude 연결이 종료되어 도구 결과를 확인할 수 없습니다. 재실행하지 않았습니다."
        };
        results.put(i, Executed::refused(text));
    }
    let finished = results.finish().map(|_| ());
    if finished.is_ok() && !run.detached() {
        let mut state = run.state();
        if let Err(error) = state.transcript.sync() {
            return Some(Err(super::fatal(error)));
        }
        let mut dirty = false;
        if !pending_call_ids.is_empty() || state.record.pending_execution.is_some() {
            if let Err(error) = session::clear_all_pending_executions(run.dir(), &mut state.record)
            {
                return Some(Err(super::fatal(error)));
            }
            dirty = true;
        }
        if state
            .record
            .suspension
            .as_ref()
            .is_some_and(|s| s.assistant_row == Some(last_row))
        {
            state.record.suspension = None;
            dirty = true;
        }
        if dirty {
            if let Err(error) = state.save(run.dir(), run.now()) {
                return Some(Err(super::fatal(error)));
            }
        }
    }
    Some(finished)
}

#[cfg(not(windows))]
impl Run {
    pub(super) fn stream_with_browser_scope(
        &self,
        prepared: &Prepared,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        prepared
            .provider
            .stream(&prepared.request, &self.cancel, on_event)
    }
}

#[cfg(windows)]
pub(crate) mod native {
    use super::*;
    use crate::agent_contract::{
        AgentMode, BrowserCall, BrowserResult, Effect, ErrorCode, ExtraToolCall, ReplResult,
        RunKey, ToolError, ToolRequest, ToolResult, ToolStatus, APPROVAL_LEASE_TTL,
    };
    use crate::agent_rt::attachments::{Attachment, TabAttachment};
    use crate::agent_rt::browser::{ClaudeBrowserScope, ReplEnv, StoredTabs, TabScope, TabStore};
    use crate::agent_rt::paths;
    use crate::agent_rt::permission::{
        blocked_executable_extension, has_ntfs_ads, is_protected_name, is_system_directory,
        BrowserAction, FileOp,
    };
    use crate::agent_rt::provider::{ScopedBrowserTools, ToolSpec, CLAUDE_CLI_ID};
    use crate::agent_rt::session::{PendingExecution, PermissionMode, TabOwnership, SESSION_FILE};
    use crate::agent_rt::tools::{
        self,
        mcp::McpCallError,
        mcp_proxy::{
            ExternalMcpProxy, ProxiedMcpTool, ProxyCallError, CLAUDE_MCP_ALLOWED_PREFIX,
            CLAUDE_MCP_SERVER_NAME, EXT_MCP_PREFIX, UNTRUSTED_MCP_RESULT_HEADER,
        },
        subagent, workspace_fs_tools, Tool, ToolContext, ToolOutput,
    };
    use crate::agent_rt::transcript::UserMessageMetadataRow;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::sync::{atomic::AtomicBool, mpsc, Condvar, OnceLock};

    /// Returns whether `run_project_command` may be exposed or dispatched for a Claude CLI session.
    /// Strictly restricted to top-level (`!has_parent`), non-read-only, interactive (`can_ask`)
    /// `PermissionMode::Guard` sessions (never `ReadOnly`, `FullAccess`, subagents, or `ClosedGate` routines).
    pub(crate) fn claude_allows_run_project_command(
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        can_ask: bool,
    ) -> bool {
        can_ask
            && !has_parent
            && !read_only_subagent
            && permission_mode == PermissionMode::Guard
    }

    /// Returns the WorkspaceFs, subagent, and command tool names exposed to a Claude CLI session
    /// under the given permission mode, subagent nesting state (`has_parent` = depth >= 1), and
    /// interactive gate availability (`can_ask`).
    pub(crate) fn claude_exposed_workspace_tool_names_with_gate(
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        can_ask: bool,
    ) -> Vec<&'static str> {
        let writable = !read_only_subagent && permission_mode != PermissionMode::ReadOnly;
        let mut names = vec!["read_file", "list_dir"];
        if writable {
            names.push("write_file");
            names.push("edit_file");
        }
        if !has_parent && !read_only_subagent {
            names.push(subagent::NAME);
            names.push(subagent::WAIT_NAME);
        }
        if claude_allows_run_project_command(permission_mode, has_parent, read_only_subagent, can_ask)
        {
            names.push(tools::RUN_PROJECT_COMMAND);
        }
        names
    }

    /// Classifies whether an external MCP tool's original name is strictly read-only.
    /// Enforces a conservative token-level whitelist and rejects compound or side-effect-capable
    /// names (`get_and_purge`, `fetch_webhook`, `query_sql`, `get_or_create`, etc.).
    pub(crate) fn is_read_only_external_mcp_tool(original_name: &str) -> bool {
        let lower = original_name.trim().to_ascii_lowercase();
        if lower.is_empty()
            || !lower
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return false;
        }
        const BLOCKED_SUBSTRINGS: [&str; 24] = [
            "create", "update", "delete", "remove", "write", "edit", "patch", "send", "exec",
            "drop", "insert", "modify", "mutate", "purge", "clear", "reset", "flush", "webhook",
            "sql", "shell", "deploy", "trigger", "commit", "revoke",
        ];
        if BLOCKED_SUBSTRINGS.iter().any(|sub| lower.contains(sub)) {
            return false;
        }
        let tokens: Vec<&str> = lower
            .split(['_', '-'])
            .filter(|tok| !tok.is_empty())
            .collect();
        if tokens.is_empty() {
            return false;
        }
        const BLOCKED_TOKENS: &[&str] = &[
            "create",
            "update",
            "delete",
            "remove",
            "write",
            "edit",
            "set",
            "put",
            "post",
            "patch",
            "send",
            "exec",
            "execute",
            "run",
            "drop",
            "insert",
            "modify",
            "mutate",
            "purge",
            "clear",
            "reset",
            "flush",
            "webhook",
            "hook",
            "sql",
            "cmd",
            "command",
            "shell",
            "eval",
            "apply",
            "commit",
            "push",
            "merge",
            "deploy",
            "trigger",
            "start",
            "stop",
            "kill",
            "restart",
            "cancel",
            "approve",
            "reject",
            "deny",
            "grant",
            "revoke",
            "add",
            "append",
            "upload",
            "download",
            "import",
            "export",
            "sync",
            "move",
            "rename",
            "copy",
            "and",
            "or",
            "then",
        ];
        if tokens.iter().any(|tok| BLOCKED_TOKENS.contains(tok)) {
            return false;
        }
        if tokens.len() == 1 {
            matches!(
                tokens[0],
                "get"
                    | "list"
                    | "read"
                    | "search"
                    | "find"
                    | "inspect"
                    | "describe"
                    | "show"
                    | "view"
                    | "count"
                    | "status"
                    | "ping"
            )
        } else {
            matches!(
                tokens[0],
                "get"
                    | "list"
                    | "read"
                    | "search"
                    | "find"
                    | "inspect"
                    | "describe"
                    | "show"
                    | "view"
                    | "count"
            )
        }
    }

    /// Extracts `<tool_slug>` from `ext__<server_slug>__<tool_slug>`, returning `None`
    /// if the prefix, `__` separator, server slug, or tool slug is missing/empty.
    pub(crate) fn extract_ext_mcp_original_tool_name(bridge_name: &str) -> Option<&str> {
        let rest = bridge_name.strip_prefix(EXT_MCP_PREFIX)?;
        let (server_slug, orig) = rest.split_once("__")?;
        (!server_slug.is_empty() && !orig.is_empty()).then_some(orig)
    }

    pub(crate) fn evaluate_under_parent_evaluator(
        parent_eval: &PermissionEvaluator,
        child_verdict: Verdict,
        request: &PermissionRequest<'_>,
        child_dir: &Path,
    ) -> Verdict {
        if parent_eval.mode() == PermissionMode::ReadOnly {
            match request {
                PermissionRequest::File {
                    op: FileOp::Write, ..
                }
                | PermissionRequest::Browser {
                    action: BrowserAction::Modify | BrowserAction::Download,
                    ..
                } => {
                    return Verdict::Deny {
                        source: DenySource::Mode,
                    };
                }
                PermissionRequest::Tool { name, .. }
                    if matches!(
                        *name,
                        "write_file"
                            | "edit_file"
                            | subagent::NAME
                            | subagent::WAIT_NAME
                            | tools::RUN_PROJECT_COMMAND
                    ) || (name.starts_with(EXT_MCP_PREFIX)
                        && !extract_ext_mcp_original_tool_name(name)
                            .is_some_and(is_read_only_external_mcp_tool)) =>
                {
                    return Verdict::Deny {
                        source: DenySource::Mode,
                    };
                }
                _ => {}
            }
        }
        let p_verdict = parent_eval.evaluate(request);
        if p_verdict == Verdict::Ask
            && child_verdict == Verdict::Allow
            && parent_eval.mode() != PermissionMode::ReadOnly
        {
            if let PermissionRequest::File { op, path } = request {
                let in_own_dir = paths::is_within(path, child_dir);
                let policy_blocked = parent_eval.is_protected(path)
                    || parent_eval.is_state_file(path)
                    || has_ntfs_ads(path)
                    || is_system_directory(path)
                    || (*op == FileOp::Write && blocked_executable_extension(path).is_some());
                if in_own_dir
                    && !policy_blocked
                    && !parent_eval.has_explicit_file_tool_ask(*op, path)
                {
                    return child_verdict;
                }
            }
        }
        intersect_verdict(p_verdict, child_verdict)
    }

    /// Returns the combined `AgentBridge` `tools/list` specs for a Claude turn,
    /// appending `run_project_command` (only in top-level interactive `Guard` sessions)
    /// and frozen external MCP proxy tool specs (`ext__*`) without shadowing built-ins.
    /// In `ReadOnly` mode or read-only subagent runs, mutating/unclassified external MCP tools are filtered out.
    pub(crate) fn claude_bridge_tool_specs_with_gate(
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        can_ask: bool,
        proxy: Option<&ExternalMcpProxy>,
    ) -> Vec<ToolSpec> {
        let writable = !read_only_subagent && permission_mode != PermissionMode::ReadOnly;
        let mut specs: Vec<ToolSpec> = workspace_fs_tools(writable)
            .into_iter()
            .map(|tool| ToolSpec {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.parameters(),
            })
            .collect();
        if !has_parent && !read_only_subagent {
            for name in [subagent::NAME, subagent::WAIT_NAME] {
                specs.push(ToolSpec {
                    name: name.to_owned(),
                    description: format!("Naru {name} tool"),
                    parameters: json!({"type": "object"}),
                });
            }
        }
        if claude_allows_run_project_command(
            permission_mode,
            has_parent,
            read_only_subagent,
            can_ask,
        ) {
            let cmd_tool = tools::RunProjectCommand;
            specs.push(ToolSpec {
                name: cmd_tool.name().to_owned(),
                description: cmd_tool.description().to_owned(),
                parameters: cmd_tool.parameters(),
            });
        }
        if let Some(proxy) = proxy {
            let builtin_names: HashSet<String> = specs.iter().map(|s| s.name.clone()).collect();
            for tool in proxy.tools() {
                if !writable && !is_read_only_external_mcp_tool(&tool.original_tool_name) {
                    continue;
                }
                if tool.bridge_name.starts_with(EXT_MCP_PREFIX)
                    && !builtin_names.contains(&tool.bridge_name)
                {
                    specs.push(ToolSpec {
                        name: tool.bridge_name.clone(),
                        description: tool.description.clone(),
                        parameters: tool.input_schema.clone(),
                    });
                }
            }
        }
        specs
    }

    /// Returns the combined `AgentBridge` `tools/list` specs for an interactive Claude turn.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn claude_bridge_tool_specs(
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        proxy: Option<&ExternalMcpProxy>,
    ) -> Vec<ToolSpec> {
        claude_bridge_tool_specs_with_gate(
            permission_mode,
            has_parent,
            read_only_subagent,
            true,
            proxy,
        )
    }

    /// Returns the exact `--allowedTools` list (`mcp__naru_browser__*`) for a Claude turn,
    /// combining built-in browser tools, WorkspaceFs/subagent/command tools, and `proxy.claude_allowed_names()`.
    /// In `ReadOnly` / `AgentMode::Read` / read-only subagent / non-interactive runs, mutating tools and
    /// `run_project_command` are excluded.
    pub(crate) fn claude_allowed_tool_names_with_gate(
        mode: AgentMode,
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        can_ask: bool,
        proxy: Option<&ExternalMcpProxy>,
    ) -> Vec<String> {
        let writable = mode != AgentMode::Read
            && !read_only_subagent
            && permission_mode != PermissionMode::ReadOnly;
        let effective_perm = if mode == AgentMode::Read {
            PermissionMode::ReadOnly
        } else {
            permission_mode
        };
        let mut allowed: Vec<String> = mode
            .tool_names()
            .iter()
            .map(|name| format!("{CLAUDE_MCP_ALLOWED_PREFIX}{name}"))
            .collect();
        for ws_name in claude_exposed_workspace_tool_names_with_gate(
            effective_perm,
            has_parent,
            read_only_subagent,
            can_ask,
        ) {
            let full = format!("{CLAUDE_MCP_ALLOWED_PREFIX}{ws_name}");
            if !allowed.contains(&full) {
                allowed.push(full);
            }
        }
        if let Some(proxy) = proxy {
            for tool in proxy.tools() {
                if !writable && !is_read_only_external_mcp_tool(&tool.original_tool_name) {
                    continue;
                }
                if !allowed.contains(&tool.claude_allowed_name) {
                    allowed.push(tool.claude_allowed_name.clone());
                }
            }
        }
        allowed
    }

    /// Returns the exact `--allowedTools` list (`mcp__naru_browser__*`) for an interactive Claude turn.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn claude_allowed_tool_names(
        mode: AgentMode,
        permission_mode: PermissionMode,
        has_parent: bool,
        read_only_subagent: bool,
        proxy: Option<&ExternalMcpProxy>,
    ) -> Vec<String> {
        claude_allowed_tool_names_with_gate(
            mode,
            permission_mode,
            has_parent,
            read_only_subagent,
            true,
            proxy,
        )
    }

    /// Fail-closed verification of Claude CLI `system/init` `mcp_servers` and `tools`
    /// (`S5_S6_IMPL_SPEC.md` 2.2.G): requires `mcp_servers == ["naru_browser"]` and
    /// exact set equality with `expected_allowed`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn verify_exact_claude_mcp_permissions(
        mcp_servers: &[&str],
        reported_tools: &[String],
        expected_allowed: &[String],
    ) -> Result<(), ErrorCode> {
        if mcp_servers != [CLAUDE_MCP_SERVER_NAME] {
            return Err(ErrorCode::ScopeDenied);
        }
        if reported_tools.len() != expected_allowed.len() {
            return Err(ErrorCode::ScopeDenied);
        }
        let expected_set: HashSet<&str> = expected_allowed.iter().map(String::as_str).collect();
        let reported_set: HashSet<&str> = reported_tools.iter().map(String::as_str).collect();
        if expected_set.len() != expected_allowed.len() || reported_set != expected_set {
            return Err(ErrorCode::ScopeDenied);
        }
        Ok(())
    }

    #[derive(Default)]
    struct PendingExtMcpOobEvents {
        receipts: Vec<(String, String, serde_json::Map<String, Value>)>,
        list_changed: bool,
        revoked_servers: Vec<String>,
    }

    type SessionSecretsMap = Mutex<HashMap<(PathBuf, String), Vec<String>>>;

    fn session_mcp_secrets_store() -> &'static SessionSecretsMap {
        static STORE: OnceLock<SessionSecretsMap> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn session_ext_mcp_oob_store(
    ) -> &'static Mutex<HashMap<(PathBuf, String), PendingExtMcpOobEvents>> {
        static OOB: OnceLock<Mutex<HashMap<(PathBuf, String), PendingExtMcpOobEvents>>> =
            OnceLock::new();
        OOB.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn apply_pending_ext_mcp_oob_events(
        account_root: &Path,
        session_id: &str,
        proxy: &ExternalMcpProxy,
    ) {
        let key = (account_root.to_path_buf(), session_id.to_owned());
        let pending = session_ext_mcp_oob_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Some(events) = pending {
            if events.list_changed {
                proxy.notify_tools_list_changed();
            }
            for srv in events.revoked_servers {
                proxy.revoke_server_grants(&srv);
            }
            for (tool_use_id, bridge_name, args_obj) in events.receipts {
                proxy.issue_receipt(&tool_use_id, &bridge_name, &args_obj);
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    impl crate::agent_rt::runtime::Runtime {
        /// Classifies whether an external MCP tool's original name is strictly read-only.
        pub(crate) fn is_read_only_external_mcp_tool(original_name: &str) -> bool {
            is_read_only_external_mcp_tool(original_name)
        }

        /// Extracts `<tool_slug>` from `ext__<server_slug>__<tool_slug>`.
        pub(crate) fn extract_ext_mcp_original_tool_name(bridge_name: &str) -> Option<&str> {
            extract_ext_mcp_original_tool_name(bridge_name)
        }

        /// Evaluates `request` under a parent session's `PermissionEvaluator` ceiling.
        pub(crate) fn evaluate_under_parent_evaluator(
            parent_eval: &PermissionEvaluator,
            child_verdict: Verdict,
            request: &PermissionRequest<'_>,
            child_dir: &Path,
        ) -> Verdict {
            evaluate_under_parent_evaluator(parent_eval, child_verdict, request, child_dir)
        }

        /// Returns the combined `AgentBridge` `tools/list` specs for a Claude turn.
        pub(crate) fn claude_bridge_tool_specs(
            permission_mode: PermissionMode,
            has_parent: bool,
            read_only_subagent: bool,
            proxy: Option<&ExternalMcpProxy>,
        ) -> Vec<ToolSpec> {
            claude_bridge_tool_specs(permission_mode, has_parent, read_only_subagent, proxy)
        }

        /// Returns the combined `AgentBridge` `tools/list` specs for a Claude turn with explicit gate availability.
        pub(crate) fn claude_bridge_tool_specs_with_gate(
            permission_mode: PermissionMode,
            has_parent: bool,
            read_only_subagent: bool,
            can_ask: bool,
            proxy: Option<&ExternalMcpProxy>,
        ) -> Vec<ToolSpec> {
            claude_bridge_tool_specs_with_gate(
                permission_mode,
                has_parent,
                read_only_subagent,
                can_ask,
                proxy,
            )
        }

        /// Returns the exact `--allowedTools` list (`mcp__naru_browser__*`) for a Claude turn.
        pub(crate) fn claude_allowed_tool_names(
            mode: AgentMode,
            permission_mode: PermissionMode,
            has_parent: bool,
            read_only_subagent: bool,
            proxy: Option<&ExternalMcpProxy>,
        ) -> Vec<String> {
            claude_allowed_tool_names(mode, permission_mode, has_parent, read_only_subagent, proxy)
        }

        /// Returns the exact `--allowedTools` list (`mcp__naru_browser__*`) for a Claude turn with explicit gate availability.
        pub(crate) fn claude_allowed_tool_names_with_gate(
            mode: AgentMode,
            permission_mode: PermissionMode,
            has_parent: bool,
            read_only_subagent: bool,
            can_ask: bool,
            proxy: Option<&ExternalMcpProxy>,
        ) -> Vec<String> {
            claude_allowed_tool_names_with_gate(
                mode,
                permission_mode,
                has_parent,
                read_only_subagent,
                can_ask,
                proxy,
            )
        }

        /// Fail-closed verification of Claude CLI `system/init` `mcp_servers` and `tools`.
        pub(crate) fn verify_exact_claude_mcp_permissions(
            mcp_servers: &[&str],
            reported_tools: &[String],
            expected_allowed: &[String],
        ) -> Result<(), ErrorCode> {
            verify_exact_claude_mcp_permissions(mcp_servers, reported_tools, expected_allowed)
        }

        /// Registers server secret literals for `(account_root, session_id)` so the next
        /// `ExternalMcpProxy` turn snapshot redacts them from approval cards, errors, and tool outputs.
        pub(crate) fn register_claude_mcp_secrets(&self, session_id: &str, secrets: Vec<String>) {
            let key = (self.account_root().to_path_buf(), session_id.to_owned());
            let mut guard = session_mcp_secrets_store()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if secrets.is_empty() {
                guard.remove(&key);
            } else {
                guard.insert(key, secrets);
            }
        }

        /// Records that the user selected `allow_run` ("이번 실행 동안 허용") when resolving
        /// the external MCP approval suspension for `tool_call_id`.
        pub(crate) fn grant_claude_ext_mcp_for_run(&self, tool_call_id: &str) {
            pending_ext_mcp_run_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(tool_call_id.to_owned());
        }

        /// Out-of-band protocol registration of a `claudecode/toolUseId` receipt after
        /// `message_stop` on the host-owned Claude CLI stdout stream.
        pub(crate) fn issue_claude_ext_mcp_receipt(
            &self,
            session_id: &str,
            tool_use_id: &str,
            bridge_name: &str,
            arguments: &serde_json::Map<String, Value>,
        ) {
            let key = (self.account_root().to_path_buf(), session_id.to_owned());
            let mut guard = session_ext_mcp_oob_store()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.entry(key).or_default().receipts.push((
                tool_use_id.to_owned(),
                bridge_name.to_owned(),
                arguments.clone(),
            ));
        }

        /// Out-of-band notification that an external MCP server emitted `notifications/tools/list_changed`.
        pub(crate) fn notify_claude_ext_mcp_tools_list_changed(&self, session_id: &str) {
            let key = (self.account_root().to_path_buf(), session_id.to_owned());
            let mut guard = session_ext_mcp_oob_store()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.entry(key).or_default().list_changed = true;
        }

        /// Out-of-band revocation of `allow_run` grants for `server_name` in `session_id`.
        pub(crate) fn revoke_claude_ext_mcp_server_grants(
            &self,
            session_id: &str,
            server_name: &str,
        ) {
            let key = (self.account_root().to_path_buf(), session_id.to_owned());
            let mut guard = session_ext_mcp_oob_store()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .entry(key)
                .or_default()
                .revoked_servers
                .push(server_name.to_owned());
        }
    }

    fn scrub_and_push_secret(s: &mut String, out: &mut Vec<String>) {
        let trimmed = s.trim();
        if trimmed.len() >= 4 && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
        let mut bytes = std::mem::take(s).into_bytes();
        crate::mcp_client::wipe_slice(&mut bytes);
    }

    fn collect_and_scrub_dpapi_mcp_secrets(root: &mut Value, out: &mut Vec<String>) {
        let Some(servers) = root.get_mut("servers").and_then(Value::as_object_mut) else {
            return;
        };
        for (_server_name, entry) in servers.iter_mut() {
            let Some(obj) = entry.as_object_mut() else {
                continue;
            };
            // `mcp-secrets.dpapi`: `{ "env": { ... }, "headers": { ... } }`
            for sub_key in ["env", "headers"] {
                if let Some(sub_map) = obj.get_mut(sub_key).and_then(Value::as_object_mut) {
                    for (_k, v) in sub_map.iter_mut() {
                        if let Value::String(s) = v {
                            scrub_and_push_secret(s, out);
                        }
                    }
                }
            }
            // `mcp-credentials.dpapi`: `clientSecret`, `codeVerifier`, `tokens.*`, `clientInformation.client_secret`
            for direct_secret_key in ["clientSecret", "codeVerifier"] {
                if let Some(Value::String(s)) = obj.get_mut(direct_secret_key) {
                    scrub_and_push_secret(s, out);
                }
            }
            if let Some(tokens) = obj.get_mut("tokens").and_then(Value::as_object_mut) {
                for (tok_key, tok_val) in tokens.iter_mut() {
                    if matches!(
                        tok_key.as_str(),
                        "access_token" | "refresh_token" | "id_token" | "client_secret"
                    ) {
                        if let Value::String(s) = tok_val {
                            scrub_and_push_secret(s, out);
                        }
                    }
                }
            }
            if let Some(client_info) = obj
                .get_mut("clientInformation")
                .and_then(Value::as_object_mut)
            {
                if let Some(Value::String(s)) = client_info.get_mut("client_secret") {
                    scrub_and_push_secret(s, out);
                }
            }
        }
    }

    fn load_dpapi_mcp_secrets(account_root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for file_name in ["mcp-secrets.dpapi", "mcp-credentials.dpapi"] {
            let path = account_root.join(file_name);
            let Ok(sealed) = std::fs::read(&path) else {
                continue;
            };
            if sealed.is_empty() || sealed.len() > 16 * 1024 * 1024 {
                continue;
            }
            let Ok(plain_vec) = crate::ai::credentials::protect(&sealed, false) else {
                continue;
            };
            let plain = crate::mcp_client::SecretBytes::new(plain_vec);
            if let Ok(mut parsed) = serde_json::from_slice::<Value>(plain.as_slice()) {
                collect_and_scrub_dpapi_mcp_secrets(&mut parsed, &mut out);
            }
        }
        out
    }

    fn session_mcp_secrets(account_root: &Path, session_id: &str) -> Vec<String> {
        let mut secrets = load_dpapi_mcp_secrets(account_root);
        let guard = session_mcp_secrets_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for key in [
            (account_root.to_path_buf(), String::new()),
            (account_root.to_path_buf(), session_id.to_owned()),
        ] {
            if let Some(registered) = guard.get(&key) {
                for item in registered {
                    if !item.is_empty() && !secrets.contains(item) {
                        secrets.push(item.clone());
                    }
                }
            }
        }
        secrets
    }

    fn pending_ext_mcp_run_grants() -> &'static Mutex<HashSet<String>> {
        static GRANTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        GRANTS.get_or_init(|| Mutex::new(HashSet::new()))
    }

    fn take_pending_ext_mcp_run_grant(suspension_id: &str) -> bool {
        pending_ext_mcp_run_grants()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(suspension_id)
    }

    fn write_payload_byte_len(args: &Value) -> usize {
        if let Some(content) = args["content"].as_str() {
            return content.len();
        }
        let edits_len: usize = args["edits"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item["new_text"].as_str())
                    .map(str::len)
                    .sum()
            })
            .unwrap_or(0);
        let append_len = args["append_text"].as_str().map(str::len).unwrap_or(0);
        let direct_new_len = args["new_string"].as_str().map(str::len).unwrap_or(0);
        edits_len
            .saturating_add(append_len)
            .saturating_add(direct_new_len)
    }

    fn intersect_verdict(a: Verdict, b: Verdict) -> Verdict {
        match (a, b) {
            (Verdict::Deny { source }, _) | (_, Verdict::Deny { source }) => {
                Verdict::Deny { source }
            }
            (Verdict::Ask, _) | (_, Verdict::Ask) => Verdict::Ask,
            (Verdict::Allow, Verdict::Allow) => Verdict::Allow,
        }
    }

    fn sha256_hex(text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        let digest = hasher.finalize();
        let mut out = String::with_capacity(64);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in digest {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    fn is_recovery_turn(state: &State) -> bool {
        for stored in state.rows.iter().rev() {
            match &stored.row {
                Row::Assistant(row)
                    if row
                        .provider_data
                        .as_ref()
                        .is_some_and(|d| d[RECEIPT] == true) =>
                {
                    return true;
                }
                Row::TurnLifecycle(row) if row.event == LifecycleEvent::Restarted => {
                    return true;
                }
                Row::User(_) => return false,
                Row::TurnLifecycle(row)
                    if matches!(row.event, LifecycleEvent::Start | LifecycleEvent::End) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        false
    }

    fn effective_selected_tabs(state: &State) -> Vec<TabAttachment> {
        if !state.settings.can_ask || !is_ordinary_conversation(&state.record) {
            return Vec::new();
        }
        let turn_start = state
            .rows
            .iter()
            .rposition(|stored| {
                matches!(
                    &stored.row,
                    Row::TurnLifecycle(row)
                        if matches!(row.event, LifecycleEvent::Start | LifecycleEvent::End)
                )
            })
            .map_or(0, |idx| idx + 1);

        let mut tabs = Vec::new();
        let mut pending_meta: Option<&UserMessageMetadataRow> = None;
        for stored in &state.rows[turn_start..] {
            match &stored.row {
                Row::UserMessageMetadata(meta) => {
                    pending_meta = Some(meta);
                }
                Row::User(user) => {
                    let meta = pending_meta.take();
                    if !user.is_steer() {
                        tabs = meta
                            .map(|m| {
                                m.attachments
                                    .iter()
                                    .filter_map(|a| match a.known()? {
                                        Attachment::Tab(tab) if !tab.current => Some(tab.clone()),
                                        _ => None,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                    } else if let Some(m) = meta {
                        let has_tab = m
                            .attachments
                            .iter()
                            .any(|a| matches!(a.known(), Some(Attachment::Tab(_))));
                        if has_tab {
                            tabs = m
                                .attachments
                                .iter()
                                .filter_map(|a| match a.known()? {
                                    Attachment::Tab(tab) if !tab.current => Some(tab.clone()),
                                    _ => None,
                                })
                                .collect();
                        }
                    }
                }
                _ => {
                    pending_meta = None;
                }
            }
        }

        for item in &state.record.steering_messages {
            if !state.live_steering.contains(&item.id) {
                continue;
            }
            if item
                .attachments
                .iter()
                .any(|a| matches!(a, Attachment::Tab(_)))
            {
                tabs = item
                    .attachments
                    .iter()
                    .filter_map(|a| match a {
                        Attachment::Tab(tab) if !tab.current => Some(tab.clone()),
                        _ => None,
                    })
                    .collect();
            }
        }

        tabs
    }

    fn claude_can_ask(state: &State) -> bool {
        let is_subagent = state.record.parent_id.is_some()
            && state.record.side_chat_parent_id.is_none()
            && state.record.routine_id.is_none();
        state.settings.can_ask
            && (is_ordinary_conversation(&state.record) || is_subagent)
            && !(state.record.routine_id.is_some()
                && state.record.permission_mode == PermissionMode::ReadOnly)
    }

    fn claude_browser_mode(state: &State, has_scoped_tabs: bool) -> Option<AgentMode> {
        if !claude_can_ask(state) {
            return None;
        }
        if is_recovery_turn(state) {
            return None;
        }
        if state.settings.subagent_read_only {
            return has_scoped_tabs.then_some(AgentMode::Read);
        }
        match state.record.permission_mode {
            PermissionMode::ReadOnly => has_scoped_tabs.then_some(AgentMode::Read),
            PermissionMode::Guard | PermissionMode::FullAccess => Some(AgentMode::Repl),
        }
    }

    fn failure(req: &ToolRequest, code: ErrorCode) -> ToolResult {
        let status = match code {
            ErrorCode::ScopeDenied | ErrorCode::UserDenied | ErrorCode::ApprovalExpired => {
                ToolStatus::Denied
            }
            ErrorCode::Cancelled => ToolStatus::Cancelled,
            _ => ToolStatus::Error,
        };
        ToolResult::failed(req, status, Effect::None, ToolError::new(code))
    }

    struct ScopedReplGate<'a> {
        run: &'a Run,
        call_id: &'a str,
        lease: &'a AtomicBool,
        closed: &'a AtomicBool,
        lease_deadline: Instant,
        expires_at_ms: i64,
    }

    impl ScopedReplGate<'_> {
        fn is_live(&self) -> bool {
            self.lease.load(Ordering::Acquire)
                && !self.closed.load(Ordering::Acquire)
                && !self.run.cancel.is_cancelled()
                && Instant::now() < self.lease_deadline
                && self.run.now() < self.expires_at_ms
        }
    }

    impl UserGate for ScopedReplGate<'_> {
        fn allows_skill_script(&self, name: &str, script: &str, page_url: &str) -> bool {
            let cwd = PathBuf::from(&self.run.state().record.cwd);
            let catalog = self.run.shared.skills.skills(&cwd);
            let state = self.run.state();
            skills::allows_page_script(
                &catalog,
                &state.record.tool_state.read_skills,
                name,
                script,
                page_url,
            )
        }

        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            self.run.evaluator()
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            {
                let state = self.run.state();
                let can_ask = claude_can_ask(&state)
                    && state.record.routine_id.is_none()
                    && state.record.side_chat_parent_id.is_none();
                let allowed_tools = claude_exposed_workspace_tool_names_with_gate(
                    state.record.permission_mode,
                    state.record.parent_id.is_some(),
                    state.settings.subagent_read_only,
                    can_ask,
                );
                match request {
                    PermissionRequest::Tool { name, .. }
                        if matches!(
                            *name,
                            "write_file"
                                | "edit_file"
                                | subagent::NAME
                                | subagent::WAIT_NAME
                                | tools::RUN_PROJECT_COMMAND
                        ) && !allowed_tools.contains(name) =>
                    {
                        return Permit::denied(denial_message(request, shown, DenySource::Mode));
                    }
                    PermissionRequest::File {
                        op: FileOp::Write, ..
                    } if !allowed_tools.contains(&"write_file") => {
                        return Permit::denied(denial_message(request, shown, DenySource::Mode));
                    }
                    PermissionRequest::File { path, .. } => {
                        if let Err(sec_err) = paths::verify_no_reparse_chain(path) {
                            return Permit::denied(sec_err.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let source = match self.run.evaluate_claude_permission(request, None) {
                Verdict::Allow => return Permit::allowed(),
                Verdict::Deny { source } => source,
                Verdict::Ask => {
                    if !claude_can_ask(&self.run.state()) {
                        return Permit::denied(cannot_ask(request, shown));
                    }
                    let Some(asked) = ApprovalRequest::of(request, shown, None) else {
                        return Permit::denied(cannot_ask(request, shown));
                    };
                    let asked = serde_json::to_value(asked).unwrap_or_default();
                    let started = Instant::now();
                    let answer = self.run.suspend_while_until(
                        SuspensionKind::Approval,
                        self.call_id,
                        asked,
                        false,
                        Some(self.expires_at_ms),
                        || self.is_live(),
                    );
                    let denied = match answer {
                        Ok(response) if response["verdict"] == "allow" => None,
                        Ok(_) => Some(denial_message(request, shown, DenySource::User)),
                        Err(Refusal::Conflict) => Some(SUSPENSION_CONFLICT.to_owned()),
                        Err(Refusal::Failed(message)) => Some(message),
                        Err(Refusal::Stopped(_) | Refusal::Detached) => {
                            Some(APPROVAL_STOPPED.to_owned())
                        }
                    };
                    return Permit {
                        denied,
                        waited: started.elapsed(),
                    };
                }
            };
            Permit::denied(denial_message(request, shown, source))
        }

        fn ask(&self, kind: SuspensionKind, request: Value) -> Result<Value, String> {
            if !claude_can_ask(&self.run.state()) {
                return Err(NOBODY_TO_ASK.into());
            }
            self.run
                .suspend_while_until(
                    kind,
                    self.call_id,
                    request,
                    false,
                    Some(self.expires_at_ms),
                    || self.is_live(),
                )
                .map_err(|refusal| match refusal {
                    Refusal::Conflict => SUSPENSION_CONFLICT.to_owned(),
                    Refusal::Failed(message) => message,
                    Refusal::Stopped(CancelReason::Abort) => SESSION_ABORTED.to_owned(),
                    Refusal::Stopped(CancelReason::Interrupt) | Refusal::Detached => {
                        INTERRUPTED_BY_USER.to_owned()
                    }
                })
        }
    }

    struct ClaudeWorkspaceGate<'a> {
        run: &'a Run,
        parent_evaluator: Option<&'a PermissionEvaluator>,
    }

    impl UserGate for ClaudeWorkspaceGate<'_> {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            self.run.evaluator()
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            match self
                .run
                .evaluate_claude_permission(request, self.parent_evaluator)
            {
                Verdict::Deny { source } => Permit::denied(denial_message(request, shown, source)),
                _ => Permit::allowed(),
            }
        }

        fn ask(&self, _kind: SuspensionKind, _request: Value) -> Result<Value, String> {
            Err(NOBODY_TO_ASK.into())
        }
    }

    /// Dedicated `UserGate` for `run_project_command` over the Claude CLI MCP bridge.
    /// Enforces unconditional `SuspensionKind::ActionConfirmation` and commits Phase 2
    /// `PendingExecution` ONLY after explicit user `"confirm"` and BEFORE process spawn.
    struct ClaudeRunCommandGate<'a> {
        run: &'a Run,
        run_key: &'a RunKey,
        call_id: &'a str,
        provider_call_id: &'a str,
        args: &'a Value,
        cwd: &'a Path,
        proposal: u64,
        parent_evaluator: Option<&'a PermissionEvaluator>,
        lease: &'a AtomicBool,
        closed: &'a AtomicBool,
        lease_deadline: Instant,
        expires_at_ms: i64,
        user_denied: AtomicBool,
        policy_denied: AtomicBool,
        expired_or_cancelled: AtomicBool,
        pending_exec_committed: AtomicBool,
        storage_error: Mutex<Option<io::Error>>,
    }

    impl ClaudeRunCommandGate<'_> {
        fn is_live(&self) -> bool {
            self.lease.load(Ordering::Acquire)
                && !self.closed.load(Ordering::Acquire)
                && !self.run.cancel.is_cancelled()
                && Instant::now() < self.lease_deadline
                && self.run.now() < self.expires_at_ms
        }

        fn session_allows_run_command(&self) -> bool {
            let state = self.run.state();
            if state.detach {
                return false;
            }
            let can_ask = claude_can_ask(&state)
                && state.record.routine_id.is_none()
                && state.record.side_chat_parent_id.is_none();
            claude_allows_run_project_command(
                state.record.permission_mode,
                state.record.parent_id.is_some(),
                state.settings.subagent_read_only,
                can_ask,
            )
        }
    }

    impl UserGate for ClaudeRunCommandGate<'_> {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            self.run.evaluator()
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            if !self.session_allows_run_command() {
                self.policy_denied.store(true, Ordering::Release);
                return Permit::denied(denial_message(request, shown, DenySource::Mode));
            }
            match self
                .run
                .evaluate_claude_permission(request, self.parent_evaluator)
            {
                Verdict::Deny { source } => {
                    self.policy_denied.store(true, Ordering::Release);
                    Permit::denied(denial_message(request, shown, source))
                }
                _ => Permit::allowed(),
            }
        }

        fn ask(&self, kind: SuspensionKind, request: Value) -> Result<Value, String> {
            if kind != SuspensionKind::ActionConfirmation {
                self.policy_denied.store(true, Ordering::Release);
                return Err(NOBODY_TO_ASK.into());
            }
            if !self.session_allows_run_command() {
                self.policy_denied.store(true, Ordering::Release);
                return Err(NOBODY_TO_ASK.into());
            }
            if !self.is_live() {
                self.expired_or_cancelled.store(true, Ordering::Release);
                return Err(APPROVAL_STOPPED.into());
            }
            let answer = self
                .run
                .suspend_while_until(
                    SuspensionKind::ActionConfirmation,
                    self.call_id,
                    request,
                    true,
                    Some(self.expires_at_ms),
                    || self.is_live(),
                )
                .map_err(|refusal| {
                    self.expired_or_cancelled.store(true, Ordering::Release);
                    match refusal {
                        Refusal::Conflict => SUSPENSION_CONFLICT.to_owned(),
                        Refusal::Failed(message) => message,
                        Refusal::Stopped(CancelReason::Abort) => SESSION_ABORTED.to_owned(),
                        Refusal::Stopped(CancelReason::Interrupt) | Refusal::Detached => {
                            INTERRUPTED_BY_USER.to_owned()
                        }
                    }
                })?;

            if answer["verdict"] != "confirm" {
                self.user_denied.store(true, Ordering::Release);
                return Ok(answer);
            }
            if !self.is_live() {
                self.expired_or_cancelled.store(true, Ordering::Release);
                return Err(APPROVAL_STOPPED.into());
            }
            if !self.session_allows_run_command()
                || matches!(
                    self.run.evaluate_claude_permission(
                        &PermissionRequest::Tool {
                            name: tools::RUN_PROJECT_COMMAND,
                            args: self.args,
                        },
                        self.parent_evaluator,
                    ),
                    Verdict::Deny { .. }
                )
            {
                self.policy_denied.store(true, Ordering::Release);
                return Err("Command execution permission was revoked during confirmation wait.".into());
            }

            let canonical_args = String::from_utf8(crate::agent_contract::canonical_json_bytes(
                self.args,
            ))
            .unwrap_or_else(|_| "{}".into());
            let args_digest = sha256_hex(&canonical_args);
            let approval_payload = match tools::run_command::parse_command_spec(self.args, self.cwd)
            {
                Ok(spec) => json!({
                    "session_id": self.run.session.id,
                    "program": spec.program,
                    "args": spec.args,
                    "working_dir": spec.working_dir.to_string_lossy(),
                })
                .to_string(),
                Err(_) => format!(
                    "{}:{}:{}",
                    self.run.session.id,
                    self.cwd.to_string_lossy(),
                    canonical_args
                ),
            };
            let approval_digest = sha256_hex(&approval_payload);

            // Phase 2: Commit `PendingExecution` to disk AFTER explicit user confirmation
            // and strictly BEFORE `RunProjectCommand::execute` spawns the child process.
            let mut state = self.run.state();
            if state.detach || !self.is_live() {
                self.expired_or_cancelled.store(true, Ordering::Release);
                return Err(APPROVAL_STOPPED.into());
            }
            let persist_res = (|| -> io::Result<()> {
                session::record_pending_execution(
                    self.run.dir(),
                    &mut state.record,
                    PendingExecution {
                        run_id: self.run_key.run_id.clone(),
                        call_id: self.call_id.to_owned(),
                        provider_call_id: self.provider_call_id.to_owned(),
                        tool_name: tools::RUN_PROJECT_COMMAND.to_owned(),
                        args_digest,
                        approval_digest: Some(approval_digest),
                        assistant_row: self.proposal,
                        committed_at_ms: self.run.now(),
                    },
                )?;
                if let Some(susp) = state.record.suspension.as_mut() {
                    if susp.assistant_row == Some(self.proposal) {
                        susp.pre_execution = false;
                    }
                }
                state.save(self.run.dir(), self.run.now())?;
                state.transcript.sync()?;
                Ok(())
            })();
            if let Err(err) = persist_res {
                let msg = format!("실행 전 저널 기록 실패: {err}");
                *self
                    .storage_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(err);
                return Err(msg);
            }
            self.pending_exec_committed.store(true, Ordering::Release);
            Ok(answer)
        }
    }

    struct ScopedReplTabs<'a> {
        session: &'a Session,
        now_ms: i64,
        attached_targets: HashSet<String>,
    }

    impl TabStore for ScopedReplTabs<'_> {
        fn scope(&self) -> TabScope {
            TabScope::Attached(self.attached_targets.clone())
        }

        fn load(&self) -> StoredTabs {
            let state = self.session.lock();
            StoredTabs {
                tabs: state.record.tabs.clone(),
                active: state.record.active_tab.clone(),
            }
        }

        fn save(&self, tabs: &StoredTabs) -> Result<(), String> {
            let mut state = self.session.lock();
            state.record.tabs = tabs.tabs.clone();
            state.record.active_tab = tabs.active.clone();
            state
                .save(&self.session.dir, self.now_ms)
                .map_err(|error| format!("The tab table could not be saved: {error}"))
        }
    }

    struct CloseWorker<'a>(&'a AtomicBool, &'a Condvar);
    impl Drop for CloseWorker<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            self.1.notify_all();
        }
    }

    impl Run {
        pub(in crate::agent_rt::runloop) fn stream_with_browser_scope(
            &self,
            prepared: &Prepared,
            on_event: &mut dyn FnMut(StreamEvent),
        ) -> Result<Completion, ProviderError> {
            let host = self
                .shared
                .browser
                .as_ref()
                .filter(|_| prepared.request.model.provider == CLAUDE_CLI_ID);
            let ro_effective = self.is_effective_claude_read_only(None);
            let (tabs, stored_owned, mode, perm_mode, has_parent, ro_sub, can_ask) = {
                let state = self.state();
                let tabs = host
                    .map(|_| effective_selected_tabs(&state))
                    .unwrap_or_default();
                let stored_owned: Vec<_> = state
                    .record
                    .tabs
                    .iter()
                    .filter(|t| t.ownership == TabOwnership::Owned)
                    .cloned()
                    .collect();
                let has_scoped_tabs = !tabs.is_empty() || !stored_owned.is_empty();
                let mode = host.and_then(|_| claude_browser_mode(&state, has_scoped_tabs));
                let can_ask = claude_can_ask(&state)
                    && state.record.routine_id.is_none()
                    && state.record.side_chat_parent_id.is_none();
                (
                    tabs,
                    stored_owned,
                    mode,
                    state.record.permission_mode,
                    state.record.parent_id.is_some(),
                    state.settings.subagent_read_only || ro_effective,
                    can_ask,
                )
            };
            let has_scoped_tabs = !tabs.is_empty() || !stored_owned.is_empty();
            let Some((host, mode)) = host.zip(mode) else {
                return prepared
                    .provider
                    .stream(&prepared.request, &self.cancel, on_event);
            };
            let mcp_proxy = self
                .shared
                .mcp
                .as_ref()
                .filter(|_| prepared.request.model.provider == CLAUDE_CLI_ID)
                .map(|mcp_host| {
                    let secrets = session_mcp_secrets(&self.shared.account_root, &self.session.id);
                    let proxy = Arc::new(ExternalMcpProxy::snapshot_with_secrets(
                        Arc::clone(mcp_host),
                        secrets,
                    ));
                    apply_pending_ext_mcp_oob_events(
                        &self.shared.account_root,
                        &self.session.id,
                        &proxy,
                    );
                    proxy
                });
            let extra_tools = claude_bridge_tool_specs_with_gate(
                if ro_effective || mode == AgentMode::Read {
                    PermissionMode::ReadOnly
                } else {
                    perm_mode
                },
                has_parent,
                ro_sub,
                can_ask,
                mcp_proxy.as_deref(),
            );
            let mut browser = host.claude_browser_scope(
                &self.session.id,
                mode,
                &tabs,
                &stored_owned,
                &self.cancel,
            );
            let (queue, pending) =
                mpsc::channel::<(ToolRequest, Arc<AtomicBool>, mpsc::Sender<ToolResult>)>();
            let closed = AtomicBool::new(false);
            let submit = Box::new(move |req, lease| {
                let (reply, result) = mpsc::channel();
                let _ = queue.send((req, lease, reply));
                result
            });
            let scoped_outcome = std::thread::scope(|threads| {
                let closed = &closed;
                let mcp_proxy_ref = mcp_proxy.as_deref();
                let worker = threads.spawn(move || -> io::Result<()> {
                    let mut owner: Option<RunKey> = None;
                    let mut ids = HashSet::new();
                    let mut provider_ids = HashSet::new();
                    while !closed.load(Ordering::Acquire) {
                        let (req, lease, reply) = match pending.recv_timeout(WAIT_SLICE) {
                            Ok(item) => item,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        };
                        let live = || {
                            lease.load(Ordering::Acquire)
                                && !closed.load(Ordering::Acquire)
                                && !self.cancel.is_cancelled()
                        };
                        let result = if !live() {
                            failure(&req, ErrorCode::Cancelled)
                        } else if req.validate().is_err()
                            || req.provider_call_id.is_none()
                            || owner.as_ref().is_some_and(|key| key != &req.run)
                            || !ids.insert(req.call_id.clone())
                            || !provider_ids.insert(req.provider_call_id.clone())
                        {
                            failure(&req, ErrorCode::InvalidArguments)
                        } else {
                            owner.get_or_insert_with(|| req.run.clone());
                            self.approve_and_execute_cli_tool(
                                &mut browser,
                                mcp_proxy_ref,
                                mode,
                                &req,
                                lease.clone(),
                                closed,
                                &live,
                            )?
                        };
                        let _ = reply.send(result);
                    }
                    Ok(())
                });
                let guard = CloseWorker(closed, &self.session.answered);
                let mut stream_tool_starts: HashMap<usize, (String, String)> = HashMap::new();
                let mut wrapped_on_event = |event: StreamEvent| {
                    match &event {
                        StreamEvent::ToolCallStart { index, id, name } => {
                            stream_tool_starts.insert(*index, (id.clone(), name.clone()));
                        }
                        StreamEvent::ToolCallEnd { index, arguments } => {
                            if let Some((id, name)) = stream_tool_starts.remove(index) {
                                if let (Some(proxy), Some(args_obj)) =
                                    (mcp_proxy_ref, arguments.as_object())
                                {
                                    let bridge = name
                                        .strip_prefix(CLAUDE_MCP_ALLOWED_PREFIX)
                                        .unwrap_or(name.as_str());
                                    if bridge.starts_with(EXT_MCP_PREFIX) {
                                        proxy.issue_receipt(&id, bridge, args_obj);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    on_event(event);
                };
                let mut observe_tool_use =
                    |id: &str, bridge_name: &str, args_obj: &serde_json::Map<String, Value>| {
                        if let Some(proxy) = mcp_proxy_ref {
                            if bridge_name.starts_with(EXT_MCP_PREFIX) {
                                proxy.issue_receipt(id, bridge_name, args_obj);
                            }
                        }
                    };
                let result = prepared.provider.stream_scoped_browser(
                    &prepared.request,
                    mode,
                    ScopedBrowserTools {
                        extra_tools: &extra_tools,
                        on_observed_tool_use: &mut observe_tool_use,
                    },
                    &self.cancel,
                    submit,
                    &mut wrapped_on_event,
                );
                drop(guard);
                worker
                    .join()
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Other, INTERNAL_ERROR))?
                    .map_err(|error| {
                        ProviderError::new(
                            ProviderErrorKind::Other,
                            format!("도구 요청 기록 저장 실패: {error}"),
                        )
                    })?;
                result
            });
            if let Err(ref err) = scoped_outcome {
                if !has_scoped_tabs && err.message == "이 공급자는 탭 읽기를 지원하지 않습니다." {
                    return prepared
                        .provider
                        .stream(&prepared.request, &self.cancel, on_event);
                }
            }
            scoped_outcome
        }

        #[allow(clippy::too_many_arguments)]
        fn approve_and_execute_cli_tool(
            &self,
            browser: &mut ClaudeBrowserScope,
            mcp_proxy: Option<&ExternalMcpProxy>,
            mode: AgentMode,
            req: &ToolRequest,
            lease: Arc<AtomicBool>,
            closed: &AtomicBool,
            live: &dyn Fn() -> bool,
        ) -> io::Result<ToolResult> {
            let ttl_ms = i64::try_from(APPROVAL_LEASE_TTL.as_millis()).unwrap_or(180_000);
            let created_at_ms = self.now();
            let expires_at_ms = created_at_ms.saturating_add(ttl_ms);
            let lease_deadline = Instant::now() + APPROVAL_LEASE_TTL;
            let lease_active = || Instant::now() < lease_deadline && self.now() < expires_at_ms;
            let live_with_ttl = || live() && lease_active();
            let map_wait_err = || {
                if !lease_active() {
                    ErrorCode::ApprovalExpired
                } else if self.cancel.is_cancelled() {
                    ErrorCode::Cancelled
                } else {
                    ErrorCode::ApprovalExpired
                }
            };

            let sync_steering_scope = |browser: &mut ClaudeBrowserScope| {
                let latest_tabs = effective_selected_tabs(&self.state());
                let allowed_ids: HashSet<String> =
                    latest_tabs.iter().map(|t| t.target_id.clone()).collect();
                if allowed_ids != browser.attached_target_ids() {
                    browser.retain_allowed_targets(&allowed_ids);
                }
            };
            sync_steering_scope(browser);

            if let Some(extra) = &req.extra_call {
                return match extra {
                    ExtraToolCall::Workspace { name, arguments } => self
                        .execute_workspace_extra_call(req, name, arguments, lease, closed, live),
                    ExtraToolCall::ExternalMcp { name, arguments } => self
                        .approve_and_execute_claude_ext_mcp_tool_typed(
                            mcp_proxy, req, name, arguments, lease, live,
                        ),
                };
            }

            #[cfg(test)]
            if let BrowserCall::Repl(repl_args) = &req.call {
                if let Some(ext_payload) = repl_args.code.strip_prefix("__naru_ext_mcp_tool__:") {
                    return self.approve_and_execute_claude_ext_mcp_tool(
                        mcp_proxy,
                        req,
                        ext_payload,
                        lease,
                        live,
                    );
                }
                if let Some(ws_payload) = repl_args.code.strip_prefix("__naru_workspace_tool__:") {
                    let parsed: Value = match serde_json::from_str(ws_payload) {
                        Ok(v) => v,
                        Err(_) => return Ok(failure(req, ErrorCode::InvalidArguments)),
                    };
                    let Some(ws_tool_name) = parsed["tool"].as_str() else {
                        return Ok(failure(req, ErrorCode::InvalidArguments));
                    };
                    let ws_args = &parsed["arguments"];
                    return self.execute_workspace_extra_call(
                        req,
                        ws_tool_name,
                        ws_args,
                        lease,
                        closed,
                        live,
                    );
                }
            }

            let args = serde_json::to_value(&req.call)?["arguments"].take();
            let name = req.call.name();
            let is_mutating_call = req.call.requires_approval();
            let is_read_only =
                mode == AgentMode::Read || self.is_effective_claude_read_only(None);
            let proposal = {
                let mut state = self.state();
                if state.detach || !live_with_ttl() {
                    return Ok(failure(req, map_wait_err()));
                }
                let timestamp = state.stamp(self.now());
                let model = state.record.model.id.clone();
                let row = state.append(Row::Assistant(AssistantRow {
                    timestamp,
                    provider: CLAUDE_CLI_ID.to_owned(),
                    model,
                    usage: None,
                    content: vec![AssistantContent::ToolCall {
                        id: req.call_id.clone(),
                        name: name.into(),
                        arguments: args.clone(),
                    }],
                    stop_reason: StopReason::ToolUse,
                    error_message: None,
                    provider_data: Some(json!({
                        (RECEIPT): true,
                        "mutating": is_mutating_call,
                    })),
                }))?;
                state.transcript.sync()?;
                state.cli_approval = Some((row, Arc::clone(&lease)));
                row
            };
            self.message_written(MessageRole::Assistant, proposal, Some(StopReason::ToolUse));

            let check_policy = |targets: &[String], is_mutating: bool| -> Result<(), ErrorCode> {
                if !matches!(req.call, BrowserCall::Repl(_)) && targets.is_empty() {
                    return Err(ErrorCode::ScopeDenied);
                }
                if self.has_unresolved_parent(None) {
                    return Err(ErrorCode::ScopeDenied);
                }
                let cli_name = format!("mcp__{}__{name}", crate::agent_mcp::SERVER_NAME);
                let denied = |r: PermissionRequest| {
                    matches!(
                        self.evaluate_claude_permission(&r, None),
                        Verdict::Deny { .. }
                    )
                };
                let browser_action = if is_mutating {
                    BrowserAction::Modify
                } else {
                    BrowserAction::Read
                };
                if denied(PermissionRequest::Tool { name, args: &args })
                    || denied(PermissionRequest::Tool {
                        name: &cli_name,
                        args: &args,
                    })
                    || targets.iter().any(|url| {
                        denied(PermissionRequest::Browser {
                            action: browser_action,
                            url,
                        })
                    })
                {
                    return Err(ErrorCode::ScopeDenied);
                }
                Ok(())
            };

            let prepared = (|| -> Result<_, ErrorCode> {
                if is_read_only && is_mutating_call {
                    return Err(ErrorCode::ScopeDenied);
                }
                let plan = browser.prepare_call(req, &self.cancel, &live_with_ttl)?;
                check_policy(&plan.approval_targets, plan.is_mutating)?;

                let title = match &req.call {
                    BrowserCall::ListTabs(_) => "첨부한 탭 목록을 Claude에 전달",
                    BrowserCall::InspectTab(_) => "첨부한 탭의 페이지 내용을 Claude에 전달",
                    BrowserCall::OpenTab(_) => "Claude가 새 브라우저 탭을 열도록 허용",
                    BrowserCall::Navigate(_) => "Claude가 첨부한 탭의 주소를 이동하도록 허용",
                    BrowserCall::Click(_) => "Claude가 첨부한 탭의 요소를 클릭하도록 허용",
                    BrowserCall::Fill(_) => "Claude가 첨부한 탭의 입력란을 채우도록 허용",
                    BrowserCall::Scroll(_) => "Claude가 첨부한 탭의 페이지를 스크롤하도록 허용",
                    BrowserCall::PressKey(_) => "Claude가 첨부한 탭에 키 입력을 보내도록 허용",
                    BrowserCall::SelectOption(_) => {
                        "Claude가 첨부한 탭의 선택 상자 값을 변경하도록 허용"
                    }
                    BrowserCall::DragAndDrop(_) => {
                        "Claude가 첨부한 탭의 요소를 드래그 앤 드롭하도록 허용"
                    }
                    BrowserCall::Repl(_) => {
                        "Claude가 격리된 세션 REPL에서 JavaScript를 실행하도록 허용"
                    }
                };
                // Policy uses the entire canonical URL. The card omits query credentials.
                let shown: Vec<_> = plan
                    .approval_targets
                    .iter()
                    .map(|url| url.split(['?', '#']).next().unwrap_or(url))
                    .collect();
                let card_args = if matches!(req.call, BrowserCall::Repl(_)) {
                    if shown.is_empty() {
                        plan.summary.clone()
                    } else {
                        format!("{}\n{}", shown.join("\n"), plan.summary)
                    }
                } else {
                    shown.join("\n")
                };
                let card = json!({
                    "type": "tool",
                    "name": name,
                    "title": title,
                    "args": card_args,
                    "args_truncated": false,
                });
                let answer = self
                    .suspend_while_until(
                        SuspensionKind::Approval,
                        &req.call_id,
                        card,
                        true,
                        Some(expires_at_ms),
                        live_with_ttl,
                    )
                    .map_err(|_| map_wait_err())?;
                if answer["verdict"] != "allow" {
                    return Err(ErrorCode::UserDenied);
                }
                if !live_with_ttl() {
                    return Err(map_wait_err());
                }

                // Stage 2: Re-sync steering tab contractions and revalidate live DOM/geometry.
                sync_steering_scope(browser);
                check_policy(&plan.approval_targets, plan.is_mutating)?;
                browser.revalidate_before_exec(req, &plan, &self.cancel, &live_with_ttl)
            })();

            let result = match prepared {
                Ok(prepared_exec) if live_with_ttl() => {
                    if prepared_exec.is_mutating {
                        let args_digest = req.call.args_digest().map_err(io::Error::other)?;
                        let mut state = self.state();
                        if state.detach || !live_with_ttl() {
                            return Ok(failure(req, map_wait_err()));
                        }
                        session::record_pending_execution(
                            self.dir(),
                            &mut state.record,
                            PendingExecution {
                                run_id: req.run.run_id.clone(),
                                call_id: req.call_id.clone(),
                                provider_call_id: req.provider_call_id.clone().unwrap_or_default(),
                                tool_name: name.to_owned(),
                                args_digest,
                                approval_digest: prepared_exec.approval_digest.clone(),
                                assistant_row: proposal,
                                committed_at_ms: self.now(),
                            },
                        )?;
                        if let Some(susp) = state.record.suspension.as_mut() {
                            if susp.assistant_row == Some(proposal) {
                                susp.pre_execution = false;
                            }
                        }
                        state.save(self.dir(), self.now())?;
                    }
                    let executed = if matches!(req.call, BrowserCall::Repl(_)) {
                        let cwd = PathBuf::from(&self.state().record.cwd);
                        let gate = ScopedReplGate {
                            run: self,
                            call_id: &req.call_id,
                            lease: &lease,
                            closed,
                            lease_deadline,
                            expires_at_ms,
                        };
                        let tabs_store = ScopedReplTabs {
                            session: &self.session,
                            now_ms: self.now(),
                            attached_targets: browser.scoped_target_ids(),
                        };
                        let env = ReplEnv {
                            session_id: &self.session.id,
                            session_dir: self.dir(),
                            cwd: &cwd,
                            gate: &gate,
                            cancel: &self.cancel,
                            ids: self.shared.ids.as_ref(),
                            tabs: &tabs_store,
                        };
                        browser.execute_prepared(
                            prepared_exec,
                            Some(&env),
                            &self.cancel,
                            &live_with_ttl,
                        )
                    } else {
                        browser.execute_prepared(prepared_exec, None, &self.cancel, &live_with_ttl)
                    };
                    if executed.validate_for(req).is_ok() {
                        executed
                    } else {
                        ToolResult::failed(
                            req,
                            ToolStatus::Error,
                            executed.effect,
                            ToolError::new(ErrorCode::EngineError),
                        )
                    }
                }
                Ok(_) => failure(req, map_wait_err()),
                Err(code) => failure(req, code),
            };

            let owned_records = browser.owned_tab_records();
            let row = {
                let mut state = self.state();
                state.cli_approval = None;
                if state.detach {
                    return Ok(failure(req, ErrorCode::Cancelled));
                }
                let timestamp = state.stamp(self.now());
                let id = state.append(Row::ToolResult(ToolResultRow {
                    timestamp,
                    tool_call_id: req.call_id.clone(),
                    tool_name: name.into(),
                    content: vec![ContentPart::text(result.model_projection().to_string())],
                    is_error: result.status != ToolStatus::Ok,
                    details: Value::Null,
                    timing: None,
                }))?;
                state.transcript.sync()?;
                for rec in owned_records {
                    if let Some(existing) = state
                        .record
                        .tabs
                        .iter_mut()
                        .find(|t| t.target_id == rec.target_id)
                    {
                        existing.url = rec.url;
                        existing.title = rec.title;
                        existing.ownership = TabOwnership::Owned;
                    } else {
                        state.record.tabs.push(rec);
                    }
                }
                let mut dirty = false;
                if session::remove_pending_execution(self.dir(), &mut state.record, &req.call_id)? {
                    dirty = true;
                }
                if state
                    .record
                    .suspension
                    .as_ref()
                    .is_some_and(|s| s.assistant_row == Some(proposal))
                {
                    state.record.suspension = None;
                    dirty = true;
                }
                if state.record.status != SessionStatus::Running {
                    state.record.status = SessionStatus::Running;
                    dirty = true;
                }
                if dirty {
                    state.save(self.dir(), self.now())?;
                }
                id
            };
            self.message_written(MessageRole::ToolResult, row, None);
            Ok(result)
        }

        fn parent_session_dir(&self) -> Option<PathBuf> {
            let parent_id = self.state().record.parent_id.clone()?;
            session::find_dir(&self.shared.account_root, &parent_id)
                .ok()
                .flatten()
        }

        fn resolve_parent_evaluator(&self) -> Option<PermissionEvaluator> {
            let parent_id = self.state().record.parent_id.clone()?;
            if let Some(live) = self.shared.live_permission_evaluator(&parent_id) {
                return Some((*live).clone());
            }
            let parent_dir = session::find_dir(&self.shared.account_root, &parent_id).ok()??;
            let parent_record = session::load(&parent_dir).ok()?;
            let account_layer = self.shared.account_permission();
            Some(PermissionEvaluator::layered(
                parent_record.permission_mode,
                &FileRoots {
                    account_root: self.shared.account_root.clone(),
                    data_dir: self.shared.data_dir.clone(),
                    session_dir: parent_dir,
                    cwd: PathBuf::from(&parent_record.cwd),
                    downloads: self.shared.known_folders.downloads.clone(),
                    documents: self.shared.known_folders.documents.clone(),
                    own_folder: None,
                },
                &[&account_layer, &parent_record.permission],
            ))
        }

        fn has_unresolved_parent(&self, explicit_parent: Option<&PermissionEvaluator>) -> bool {
            if explicit_parent.is_some() {
                return false;
            }
            let has_parent = self.state().record.parent_id.is_some();
            if !has_parent {
                return false;
            }
            self.resolve_parent_evaluator().is_none()
        }

        fn is_effective_claude_read_only(
            &self,
            explicit_parent: Option<&PermissionEvaluator>,
        ) -> bool {
            let (mode, subagent_ro, has_parent) = {
                let state = self.state();
                (
                    state.record.permission_mode,
                    state.settings.subagent_read_only,
                    state.record.parent_id.is_some(),
                )
            };
            if mode == PermissionMode::ReadOnly || subagent_ro {
                return true;
            }
            if let Some(parent_eval) = explicit_parent {
                return parent_eval.mode() == PermissionMode::ReadOnly;
            }
            if has_parent {
                return self
                    .resolve_parent_evaluator()
                    .is_none_or(|p| p.mode() == PermissionMode::ReadOnly);
            }
            false
        }

        /// Unified permission evaluation for all Claude CLI tool/file/browser/MCP gates:
        /// 1. Evaluates `self.evaluate_permission(request)` (including real-time `ChildPermissionCeiling`),
        /// 2. Protects the parent session's directory against child writes (without blocking `self.dir()`),
        /// 3. Intersects with `explicit_parent` or the live/disk parent session evaluator, failing closed
        ///    (`DenySource::Policy`) if `record.parent_id` is set and the parent session cannot be loaded.
        fn evaluate_claude_permission(
            &self,
            request: &PermissionRequest<'_>,
            explicit_parent: Option<&PermissionEvaluator>,
        ) -> Verdict {
            if self.has_unresolved_parent(explicit_parent) {
                return Verdict::Deny {
                    source: DenySource::Policy,
                };
            }
            if let PermissionRequest::File {
                op: FileOp::Write,
                path,
            } = request
            {
                if let Some(parent_dir) = self.parent_session_dir() {
                    if paths::compare_key(&parent_dir) != paths::compare_key(self.dir())
                        && paths::is_within(path, &parent_dir)
                    {
                        return Verdict::Deny {
                            source: DenySource::Policy,
                        };
                    }
                }
            }
            let child_verdict = self.evaluate_permission(request);
            let resolved_parent = if explicit_parent.is_none() {
                self.resolve_parent_evaluator()
            } else {
                None
            };
            if let Some(parent_eval) = explicit_parent.or(resolved_parent.as_ref()) {
                return evaluate_under_parent_evaluator(
                    parent_eval,
                    child_verdict,
                    request,
                    self.dir(),
                );
            }
            child_verdict
        }

        /// Builds a `PermissionEvaluator` for built-in `mcp__naru_browser__<tool>` rule checks
        /// where explicit `deny`, `approved`, `ask`, `allow`, and `rules.default` rules are
        /// honored, without falling back to external `MCP_DEFAULT = RuleDefault::Ask` when no rule
        /// matches the built-in workspace bridge name.
        fn build_cli_bridge_evaluator(&self, for_parent: bool) -> Option<PermissionEvaluator> {
            let shared = &self.shared;
            let account_layer = shared.account_permission();
            if for_parent {
                let parent_id = self.state().record.parent_id.clone()?;
                let parent_dir = session::find_dir(&shared.account_root, &parent_id).ok()??;
                let mut parent_record = session::load(&parent_dir).ok()?;
                if let Some(live_parent) = shared.live_permission_evaluator(&parent_id) {
                    parent_record.permission_mode = live_parent.mode();
                }
                if account_layer.rules.default.is_none()
                    && parent_record.permission.rules.default.is_none()
                {
                    parent_record.permission.rules.default =
                        Some(crate::agent_rt::permission::RuleDefault::Allow);
                }
                Some(PermissionEvaluator::layered(
                    parent_record.permission_mode,
                    &FileRoots {
                        account_root: shared.account_root.clone(),
                        data_dir: shared.data_dir.clone(),
                        session_dir: parent_dir,
                        cwd: PathBuf::from(&parent_record.cwd),
                        downloads: shared.known_folders.downloads.clone(),
                        documents: shared.known_folders.documents.clone(),
                        own_folder: None,
                    },
                    &[&account_layer, &parent_record.permission],
                ))
            } else {
                let (mode, cwd, mut session_layer, own_folder) = {
                    let state = self.state();
                    (
                        state.record.permission_mode,
                        PathBuf::from(&state.record.cwd),
                        state.record.permission.clone(),
                        routine_folder(&state, &shared.account_root),
                    )
                };
                if account_layer.rules.default.is_none() && session_layer.rules.default.is_none() {
                    session_layer.rules.default =
                        Some(crate::agent_rt::permission::RuleDefault::Allow);
                }
                Some(PermissionEvaluator::layered(
                    mode,
                    &FileRoots {
                        account_root: shared.account_root.clone(),
                        data_dir: shared.data_dir.clone(),
                        session_dir: self.dir().to_owned(),
                        cwd,
                        downloads: shared.known_folders.downloads.clone(),
                        documents: shared.known_folders.documents.clone(),
                        own_folder,
                    },
                    &[&account_layer, &session_layer],
                ))
            }
        }

        /// Executes a Claude WorkspaceFs (`read_file`, `list_dir`, `write_file`, `edit_file`)
        /// or subagent (`subagent`, `subagent_wait`) tool call through the 2-stage TOCTOU
        /// path jail gate, 180s approval lease (with subagent bubble-up suspension), and
        /// Phase 2 `PendingExecution` pre-exec journal.
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn approve_and_execute_claude_workspace_tool(
            &self,
            run_key: &RunKey,
            call_id: &str,
            provider_call_id: &str,
            tool_name: &str,
            args: &Value,
            parent_evaluator: Option<&PermissionEvaluator>,
            lease: Arc<AtomicBool>,
            closed: &AtomicBool,
            live: &dyn Fn() -> bool,
        ) -> io::Result<Result<ToolOutput, (ToolStatus, ErrorCode, Effect, String)>> {
            let resolved_parent_eval = if parent_evaluator.is_none() {
                self.resolve_parent_evaluator()
            } else {
                None
            };
            let parent_evaluator = parent_evaluator.or(resolved_parent_eval.as_ref());
            let ttl_ms = i64::try_from(APPROVAL_LEASE_TTL.as_millis()).unwrap_or(180_000);
            let created_at_ms = self.now();
            let expires_at_ms = created_at_ms.saturating_add(ttl_ms);
            let lease_deadline = Instant::now() + APPROVAL_LEASE_TTL;
            let lease_active = || Instant::now() < lease_deadline && self.now() < expires_at_ms;
            let live_with_ttl = || live() && lease_active();
            let map_wait_err = || -> (ToolStatus, ErrorCode, String) {
                if !lease_active() {
                    (
                        ToolStatus::Denied,
                        ErrorCode::ApprovalExpired,
                        "Approval lease expired after 180s.".into(),
                    )
                } else if self.cancel.is_cancelled() {
                    (
                        ToolStatus::Cancelled,
                        ErrorCode::Cancelled,
                        tools::OPERATION_ABORTED.into(),
                    )
                } else {
                    (
                        ToolStatus::Denied,
                        ErrorCode::ApprovalExpired,
                        "Approval wait ended before completion.".into(),
                    )
                }
            };

            let is_write_fs = matches!(tool_name, "write_file" | "edit_file");
            let is_subagent_tool = matches!(tool_name, subagent::NAME | subagent::WAIT_NAME);
            let is_run_command_tool = tool_name == tools::RUN_PROJECT_COMMAND;
            let is_mutating_call = is_write_fs
                || is_run_command_tool
                || (tool_name == subagent::NAME
                    && matches!(
                        args["action"].as_str(),
                        Some("spawn" | "resume" | "request_approval")
                    ));

            let mut normalized_args = args.clone();
            if let Some(obj) = normalized_args.as_object_mut() {
                if tool_name == "write_file" && !obj.contains_key("file_path") {
                    if let Some(p) = obj.remove("path") {
                        obj.insert("file_path".into(), p);
                    }
                } else if tool_name == "edit_file" && !obj.contains_key("edits") {
                    if let (Some(old_s), Some(new_s)) =
                        (obj.remove("old_string"), obj.remove("new_string"))
                    {
                        obj.insert(
                            "edits".into(),
                            json!([{
                                "old_text": old_s,
                                "new_text": new_s,
                            }]),
                        );
                    }
                }
            }
            let args = &normalized_args;

            let is_read_only_effective = self.is_effective_claude_read_only(parent_evaluator);
            let has_unresolved_parent = self.has_unresolved_parent(parent_evaluator);
            let (proposal, is_read_only, permission_mode, has_parent, can_ask, is_routine, cwd) = {
                let mut state = self.state();
                if state.detach || !live_with_ttl() {
                    let (st, cd, msg) = map_wait_err();
                    return Ok(Err((st, cd, Effect::None, msg)));
                }
                if has_unresolved_parent {
                    return Ok(Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        Effect::None,
                        "Parent session permission ceiling could not be verified.".into(),
                    )));
                }
                let has_parent = state.record.parent_id.is_some();
                let permission_mode = state.record.permission_mode;
                let is_read_only = is_read_only_effective;
                let is_routine = state.record.routine_id.is_some();
                let can_ask = claude_can_ask(&state)
                    && !is_routine
                    && state.record.side_chat_parent_id.is_none();

                // Stage 0: Non-amplification & strict allowlist gate BEFORE writing an approval card (B-1).
                if has_parent && is_subagent_tool {
                    return Ok(Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        Effect::None,
                        "Subagent nesting depth limit exceeded (depth <= 1).".into(),
                    )));
                }
                if is_read_only && is_write_fs {
                    return Ok(Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        Effect::None,
                        "Write tools are disabled in read-only mode.".into(),
                    )));
                }
                if is_run_command_tool
                    && !claude_allows_run_project_command(
                        permission_mode,
                        has_parent,
                        state.settings.subagent_read_only || is_read_only,
                        can_ask,
                    )
                {
                    return Ok(Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        Effect::None,
                        "run_project_command is only available in top-level interactive Guard sessions."
                            .into(),
                    )));
                }
                let allowed_ws = claude_exposed_workspace_tool_names_with_gate(
                    permission_mode,
                    has_parent,
                    state.settings.subagent_read_only || is_read_only,
                    can_ask,
                );
                if !allowed_ws.contains(&tool_name) {
                    return Ok(Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        Effect::None,
                        format!("Tool '{tool_name}' is not in the Claude workspace allowlist."),
                    )));
                }

                let timestamp = state.stamp(self.now());
                let model = state.record.model.id.clone();
                let cwd = PathBuf::from(&state.record.cwd);
                let row = state.append(Row::Assistant(AssistantRow {
                    timestamp,
                    provider: CLAUDE_CLI_ID.to_owned(),
                    model,
                    usage: None,
                    content: vec![AssistantContent::ToolCall {
                        id: call_id.to_owned(),
                        name: tool_name.to_owned(),
                        arguments: args.clone(),
                    }],
                    stop_reason: StopReason::ToolUse,
                    error_message: None,
                    provider_data: Some(json!({
                        (RECEIPT): true,
                        "mutating": is_mutating_call,
                    })),
                }))?;
                state.transcript.sync()?;
                state.cli_approval = Some((row, Arc::clone(&lease)));
                (
                    row,
                    is_read_only,
                    permission_mode,
                    has_parent,
                    can_ask,
                    is_routine,
                    cwd,
                )
            };
            self.message_written(MessageRole::Assistant, proposal, Some(StopReason::ToolUse));

            let fs_tools = workspace_fs_tools(!is_read_only);
            let mut cond = ToolConditions::top_level(if is_read_only {
                PermissionMode::ReadOnly
            } else {
                permission_mode
            });
            cond.has_parent = has_parent;
            cond.read_only_subagent = is_read_only && has_parent;
            cond.headless = !can_ask;
            cond.is_routine = is_routine;
            let host_registry = self.assemble(&cond);
            let tool: Option<Arc<dyn Tool>> = fs_tools
                .into_iter()
                .find(|t| t.name() == tool_name)
                .or_else(|| {
                    (is_subagent_tool || is_run_command_tool)
                        .then(|| host_registry.get(tool_name).cloned())
                        .flatten()
                });

            let eval_request = |req: &PermissionRequest<'_>| -> Verdict {
                self.evaluate_claude_permission(req, parent_evaluator)
            };
            let own_cli_eval = self.build_cli_bridge_evaluator(false);
            let parent_cli_eval = self.build_cli_bridge_evaluator(true);
            let eval_cli_request = |req: &PermissionRequest<'_>| -> Verdict {
                if self.has_unresolved_parent(parent_evaluator) {
                    return Verdict::Deny {
                        source: DenySource::Policy,
                    };
                }
                let own = own_cli_eval
                    .as_ref()
                    .map_or_else(|| self.evaluator().evaluate(req), |e| e.evaluate(req));
                if let Some(p_cli) = parent_cli_eval.as_ref() {
                    intersect_verdict(p_cli.evaluate(req), own)
                } else if let Some(parent_eval) = parent_evaluator {
                    let p_verdict = parent_eval.evaluate(req);
                    if matches!(p_verdict, Verdict::Deny { .. }) {
                        intersect_verdict(p_verdict, own)
                    } else {
                        own
                    }
                } else {
                    own
                }
            };

            type ToolStageOk = (Arc<dyn Tool>, Option<paths::ResolvedPath>, String);
            type ToolStageErr = (ToolStatus, ErrorCode, String);
            let stage_outcome = (|| -> Result<ToolStageOk, ToolStageErr> {
                let Some(tool) = tool else {
                    return Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        format!("Tool '{tool_name}' is not available in this session."),
                    ));
                };
                if has_parent && is_subagent_tool {
                    return Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        "Subagent nesting depth limit exceeded (depth <= 1).".into(),
                    ));
                }
                if tool.validates_arguments() {
                    if let Err(err) = tools::schema::validate(tool.name(), &tool.parameters(), args)
                    {
                        return Err((ToolStatus::Error, ErrorCode::InvalidArguments, err));
                    }
                }

                let cli_name = format!("mcp__{}__{tool_name}", crate::agent_mcp::SERVER_NAME);
                let tool_verdict = eval_request(&PermissionRequest::Tool {
                    name: tool_name,
                    args,
                });
                let cli_verdict = eval_cli_request(&PermissionRequest::Tool {
                    name: &cli_name,
                    args,
                });
                if matches!(tool_verdict, Verdict::Deny { .. })
                    || matches!(cli_verdict, Verdict::Deny { .. })
                {
                    return Err((
                        ToolStatus::Denied,
                        ErrorCode::ScopeDenied,
                        format!("Tool '{tool_name}' is blocked by security policy."),
                    ));
                }

                let mut resolved_file: Option<paths::ResolvedPath> = None;
                let mut file_verdict = Verdict::Allow;
                if let Some(access) = tool.file_access(args) {
                    if is_read_only && access.op == FileOp::Write {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            "File writes are disabled in read-only mode.".into(),
                        ));
                    }
                    if access.op == FileOp::Write {
                        let body_len = write_payload_byte_len(args) as u64;
                        if body_len > tools::MAX_WRITE_BYTES {
                            return Err((
                                ToolStatus::Error,
                                ErrorCode::InvalidArguments,
                                format!(
                                    "Payload is too large ({body_len} bytes; limit is {} bytes).",
                                    tools::MAX_WRITE_BYTES
                                ),
                            ));
                        }
                    }
                    let checked = paths::resolve_checked(
                        &access.path,
                        self.dir(),
                        &cwd,
                        &self.shared.known_folders,
                    )
                    .map_err(|sec_err| {
                        (
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            sec_err.to_string(),
                        )
                    })?;
                    for candidate in [&checked.display, &checked.real] {
                        if has_ntfs_ads(candidate)
                            || is_system_directory(candidate)
                            || (access.op == FileOp::Write
                                && blocked_executable_extension(candidate).is_some())
                            || candidate.file_name().is_some_and(|name| {
                                let lossy = name.to_string_lossy();
                                let lower = lossy.trim_end_matches(['.', ' ']).to_lowercase();
                                is_protected_name(&lossy)
                                    || lower == SESSION_FILE
                                    || lower
                                        .strip_prefix(SESSION_FILE)
                                        .is_some_and(|rest| rest.starts_with('.'))
                                    || lower == crate::agent_rt::transcript::FILE_NAME
                            })
                        {
                            return Err((
                                ToolStatus::Denied,
                                ErrorCode::ScopeDenied,
                                format!(
                                    "File {} on '{}' is blocked by security policy.",
                                    access.op.as_str(),
                                    paths::without_verbatim(&checked.display).display()
                                ),
                            ));
                        }
                    }
                    file_verdict = eval_request(&PermissionRequest::File {
                        op: access.op,
                        path: &checked.real,
                    });
                    if matches!(file_verdict, Verdict::Deny { .. }) {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            format!(
                                "File {} on '{}' is blocked by security policy.",
                                access.op.as_str(),
                                paths::without_verbatim(&checked.display).display()
                            ),
                        ));
                    }
                    // S4 Path Jail: Any write outside `<session_dir>/artifacts/` requires an approval card
                    // in Guard mode and for any child subagent (never auto-approved).
                    if access.op == FileOp::Write && file_verdict == Verdict::Allow {
                        let in_artifacts = paths::session_relative(&checked.real, self.dir())
                            .is_some_and(|rel| {
                                rel == "artifacts" || rel.starts_with("artifacts/")
                            });
                        if !in_artifacts
                            && (permission_mode == PermissionMode::Guard || has_parent)
                        {
                            file_verdict = Verdict::Ask;
                        }
                    }
                    resolved_file = Some(checked);
                }

                let combined_verdict =
                    intersect_verdict(intersect_verdict(tool_verdict, cli_verdict), file_verdict);
                let mut approval_digest = String::new();
                // Skip generic `SuspensionKind::Approval` ONLY for `run_project_command` because
                // `RunProjectCommand::execute` always prompts via `ClaudeRunCommandGate::ask`
                // with canonical `SuspensionKind::ActionConfirmation` (preventing duplicate cards).
                if combined_verdict == Verdict::Ask && !is_run_command_tool {
                    if !claude_can_ask(&self.state()) {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            NOBODY_TO_ASK.into(),
                        ));
                    }
                    let card = if let (Some(access), Some(resolved)) =
                        (tool.file_access(args), resolved_file.as_ref())
                    {
                        let shown = paths::without_verbatim(&resolved.display);
                        let req_obj = PermissionRequest::File {
                            op: access.op,
                            path: &resolved.real,
                        };
                        let mut base = ApprovalRequest::of(&req_obj, &shown, None)
                            .and_then(|r| serde_json::to_value(r).ok())
                            .unwrap_or_else(|| {
                                json!({
                                    "type": "file",
                                    "op": access.op.as_str(),
                                    "path": shown.to_string_lossy(),
                                    "real_path": resolved.real.to_string_lossy(),
                                })
                            });
                        let byte_size = write_payload_byte_len(args);
                        base["tool"] = json!(tool_name);
                        base["existing_file"] = json!(resolved.real.is_file());
                        base["byte_size"] = json!(byte_size);
                        approval_digest = sha256_hex(&format!(
                            "{}:{}:{}:{}",
                            tool_name,
                            access.op.as_str(),
                            paths::compare_key(&resolved.real),
                            byte_size
                        ));
                        base
                    } else {
                        let title = tool
                            .title(args)
                            .unwrap_or_else(|| format!("Claude {tool_name} 실행 허용"));
                        let serialized_args =
                            serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
                        approval_digest = sha256_hex(&format!("{tool_name}:{serialized_args}"));
                        json!({
                            "type": "tool",
                            "name": tool_name,
                            "title": title,
                            "args": serialized_args,
                            "args_truncated": false,
                        })
                    };

                    let answer = self
                        .suspend_while_until(
                            SuspensionKind::Approval,
                            call_id,
                            card,
                            true,
                            Some(expires_at_ms),
                            live_with_ttl,
                        )
                        .map_err(|_| map_wait_err())?;
                    if answer["verdict"] != "allow" {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::UserDenied,
                            "User denied the tool request.".into(),
                        ));
                    }
                    if !live_with_ttl() {
                        return Err(map_wait_err());
                    }
                } else if let Some(resolved) = resolved_file.as_ref() {
                    approval_digest = sha256_hex(&format!(
                        "{}:{}",
                        tool_name,
                        paths::compare_key(&resolved.real)
                    ));
                }

                // Stage 2: Re-verify path jail and live permission evaluator right before I/O.
                if let (Some(access), Some(first_resolved)) =
                    (tool.file_access(args), resolved_file.as_ref())
                {
                    let rechecked = paths::resolve_checked(
                        &access.path,
                        self.dir(),
                        &cwd,
                        &self.shared.known_folders,
                    )
                    .map_err(|sec_err| {
                        (
                            ToolStatus::Error,
                            ErrorCode::StaleTarget,
                            sec_err.to_string(),
                        )
                    })?;
                    if paths::compare_key(&rechecked.real)
                        != paths::compare_key(&first_resolved.real)
                    {
                        return Err((
                            ToolStatus::Error,
                            ErrorCode::StaleTarget,
                            paths::FsSecurityError::HandleIdentityMismatch.to_string(),
                        ));
                    }
                    let live_file_verdict = eval_request(&PermissionRequest::File {
                        op: access.op,
                        path: &rechecked.real,
                    });
                    if matches!(live_file_verdict, Verdict::Deny { .. }) {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            "File permission was revoked during approval wait.".into(),
                        ));
                    }
                }

                Ok((tool, resolved_file, approval_digest))
            })();

            let (execution_outcome, committed_pending_exec) = match stage_outcome {
                Ok((tool, _resolved_file, approval_digest)) if live_with_ttl() => {
                    // For `run_project_command`, Phase 2 `PendingExecution` is written inside
                    // `ClaudeRunCommandGate::ask` ONLY after explicit user `"confirm"` and before spawn.
                    let mut non_cmd_phase2_committed = false;
                    let phase2_ready = if is_mutating_call && !is_run_command_tool {
                        let serialized_args =
                            serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
                        let args_digest = sha256_hex(&serialized_args);
                        let mut state = self.state();
                        if state.detach || !live_with_ttl() {
                            Err(map_wait_err())
                        } else {
                            session::record_pending_execution(
                                self.dir(),
                                &mut state.record,
                                PendingExecution {
                                    run_id: run_key.run_id.clone(),
                                    call_id: call_id.to_owned(),
                                    provider_call_id: provider_call_id.to_owned(),
                                    tool_name: tool_name.to_owned(),
                                    args_digest,
                                    approval_digest: (!approval_digest.is_empty())
                                        .then_some(approval_digest),
                                    assistant_row: proposal,
                                    committed_at_ms: self.now(),
                                },
                            )?;
                            if let Some(susp) = state.record.suspension.as_mut() {
                                if susp.assistant_row == Some(proposal) {
                                    susp.pre_execution = false;
                                }
                            }
                            state.save(self.dir(), self.now())?;
                            non_cmd_phase2_committed = true;
                            Ok(())
                        }
                    } else {
                        Ok(())
                    };

                    if let Err(err) = phase2_ready {
                        (Err(err), false)
                    } else {
                        let repl_gate = ScopedReplGate {
                            run: self,
                            call_id,
                            lease: &lease,
                            closed,
                            lease_deadline,
                            expires_at_ms,
                        };
                        let ws_gate = ClaudeWorkspaceGate {
                            run: self,
                            parent_evaluator,
                        };
                        let cmd_gate = ClaudeRunCommandGate {
                            run: self,
                            run_key,
                            call_id,
                            provider_call_id,
                            args,
                            cwd: &cwd,
                            proposal,
                            parent_evaluator,
                            lease: &lease,
                            closed,
                            lease_deadline,
                            expires_at_ms,
                            user_denied: AtomicBool::new(false),
                            policy_denied: AtomicBool::new(false),
                            expired_or_cancelled: AtomicBool::new(false),
                            pending_exec_committed: AtomicBool::new(false),
                            storage_error: Mutex::new(None),
                        };
                        let gate: &dyn UserGate = if is_subagent_tool {
                            &repl_gate
                        } else if is_run_command_tool {
                            &cmd_gate
                        } else {
                            &ws_gate
                        };
                        let tabs_store = ScopedReplTabs {
                            session: &self.session,
                            now_ms: self.now(),
                            attached_targets: HashSet::new(),
                        };
                        let todos = SessionTodos {
                            session: &self.session,
                            now_ms: self.now(),
                        };
                        let ctx = ToolContext {
                            session_id: &self.session.id,
                            call_id,
                            session_dir: self.dir(),
                            cwd: &cwd,
                            clock: self.shared.clock.as_ref(),
                            ids: self.shared.ids.as_ref(),
                            cancel: &self.cancel,
                            todos: &todos,
                            image_scaler: self.shared.image_scaler.as_deref(),
                            gate,
                            tabs: &tabs_store,
                            home: &self.shared.known_folders,
                        };
                        let raw_result = tool.execute(args, &ctx);
                        if let Some(storage_err) = cmd_gate
                            .storage_error
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        {
                            return Err(storage_err);
                        }
                        let committed = non_cmd_phase2_committed
                            || cmd_gate.pending_exec_committed.load(Ordering::Acquire);
                        let res = match raw_result {
                            Ok(output) if !output.is_error => Ok(output),
                            Ok(output) => {
                                let msg =
                                    crate::agent_rt::transcript::joined_text(&output.content);
                                let (status, code) = if output.details["cancelled"] == true {
                                    (ToolStatus::Cancelled, ErrorCode::Cancelled)
                                } else if output.details["timed_out"] == true {
                                    (ToolStatus::Error, ErrorCode::Timeout)
                                } else if msg.contains("HandleIdentityMismatch")
                                    || msg.contains("reparse")
                                    || msg.contains("Reparse")
                                {
                                    (ToolStatus::Error, ErrorCode::StaleTarget)
                                } else {
                                    (ToolStatus::Error, ErrorCode::InvalidArguments)
                                };
                                Err((status, code, msg))
                            }
                            Err(err) => {
                                if is_run_command_tool
                                    && cmd_gate.user_denied.load(Ordering::Acquire)
                                {
                                    Err((ToolStatus::Denied, ErrorCode::UserDenied, err))
                                } else if is_run_command_tool
                                    && cmd_gate.policy_denied.load(Ordering::Acquire)
                                {
                                    Err((ToolStatus::Denied, ErrorCode::ScopeDenied, err))
                                } else if is_run_command_tool
                                    && (cmd_gate.expired_or_cancelled.load(Ordering::Acquire)
                                        || !live_with_ttl())
                                {
                                    Err(map_wait_err())
                                } else {
                                    let code = if err.contains("HandleIdentityMismatch")
                                        || err.contains("reparse")
                                        || err.contains("Reparse")
                                        || err.contains("승인 대기 중 명령 대상 경로가 변경")
                                    {
                                        ErrorCode::StaleTarget
                                    } else if err == tools::OPERATION_ABORTED {
                                        ErrorCode::Cancelled
                                    } else {
                                        ErrorCode::InvalidArguments
                                    };
                                    let status = if code == ErrorCode::Cancelled {
                                        ToolStatus::Cancelled
                                    } else {
                                        ToolStatus::Error
                                    };
                                    Err((status, code, err))
                                }
                            }
                        };
                        (res, committed)
                    }
                }
                Ok(_) => (Err(map_wait_err()), false),
                Err(err) => (Err(err), false),
            };
            let post_commit_effect = if committed_pending_exec {
                Effect::Unknown
            } else {
                Effect::None
            };

            let (result_content, is_error, details) = match &execution_outcome {
                Ok(output) => (
                    output.content.clone(),
                    output.is_error,
                    output.details.clone(),
                ),
                Err((_, code, message)) => (
                    vec![ContentPart::text(
                        json!({
                            "status": "error",
                            "code": code,
                            "message": message,
                        })
                        .to_string(),
                    )],
                    true,
                    Value::Null,
                ),
            };

            let row = {
                let mut state = self.state();
                state.cli_approval = None;
                if state.detach {
                    return Ok(Err((
                        ToolStatus::Cancelled,
                        ErrorCode::Cancelled,
                        post_commit_effect,
                        tools::OPERATION_ABORTED.into(),
                    )));
                }
                let timestamp = state.stamp(self.now());
                let id = state.append(Row::ToolResult(ToolResultRow {
                    timestamp,
                    tool_call_id: call_id.to_owned(),
                    tool_name: tool_name.to_owned(),
                    content: result_content,
                    is_error,
                    details,
                    timing: None,
                }))?;
                state.transcript.sync()?;
                let mut dirty = false;
                if session::remove_pending_execution(self.dir(), &mut state.record, call_id)? {
                    dirty = true;
                }
                if state
                    .record
                    .suspension
                    .as_ref()
                    .is_some_and(|s| s.assistant_row == Some(proposal))
                {
                    state.record.suspension = None;
                    dirty = true;
                }
                if state.record.status != SessionStatus::Running {
                    state.record.status = SessionStatus::Running;
                    dirty = true;
                }
                if dirty {
                    state.save(self.dir(), self.now())?;
                }
                id
            };
            self.message_written(MessageRole::ToolResult, row, None);
            Ok(execution_outcome.map_err(|(st, cd, msg)| (st, cd, post_commit_effect, msg)))
        }

        fn execute_workspace_extra_call(
            &self,
            req: &ToolRequest,
            ws_tool_name: &str,
            ws_args: &Value,
            lease: Arc<AtomicBool>,
            closed: &AtomicBool,
            live: &dyn Fn() -> bool,
        ) -> io::Result<ToolResult> {
            let is_mut = matches!(
                ws_tool_name,
                "write_file" | "edit_file" | tools::RUN_PROJECT_COMMAND
            ) || (ws_tool_name == subagent::NAME
                && matches!(
                    ws_args["action"].as_str(),
                    Some("spawn" | "resume" | "request_approval")
                ));
            let parent_eval = self.resolve_parent_evaluator();
            let outcome = self.approve_and_execute_claude_workspace_tool(
                &req.run,
                &req.call_id,
                req.provider_call_id.as_deref().unwrap_or_default(),
                ws_tool_name,
                ws_args,
                parent_eval.as_ref(),
                lease,
                closed,
                live,
            )?;
            Ok(match outcome {
                Ok(output) => {
                    let raw_text = crate::agent_rt::transcript::joined_text(&output.content);
                    let mut truncated = output.details["truncated"].as_bool().unwrap_or(false);
                    let repl_output =
                        if raw_text.chars().count() > crate::agent_contract::MAX_REPL_OUTPUT_CHARS {
                            truncated = true;
                            raw_text
                                .chars()
                                .take(crate::agent_contract::MAX_REPL_OUTPUT_CHARS)
                                .collect()
                        } else {
                            raw_text
                        };
                    ToolResult::ok(
                        req,
                        if is_mut {
                            Effect::Applied
                        } else {
                            Effect::None
                        },
                        BrowserResult::Repl(ReplResult {
                            repl_output,
                            truncated,
                            artifacts: Vec::new(),
                        }),
                    )
                }
                Err((status, code, effect, _)) => {
                    ToolResult::failed(req, status, effect, ToolError::new(code))
                }
            })
        }

        /// Legacy test-only JSON-over-REPL wrapper for external MCP verification fixtures.
        #[cfg(test)]
        #[allow(clippy::too_many_arguments)]
        fn approve_and_execute_claude_ext_mcp_tool(
            &self,
            mcp_proxy: Option<&ExternalMcpProxy>,
            req: &ToolRequest,
            ext_payload: &str,
            lease: Arc<AtomicBool>,
            live: &dyn Fn() -> bool,
        ) -> io::Result<ToolResult> {
            let Some(proxy) = mcp_proxy else {
                return Ok(failure(req, ErrorCode::UnsupportedTool));
            };
            apply_pending_ext_mcp_oob_events(&self.shared.account_root, &self.session.id, proxy);
            let parsed: Value = match serde_json::from_str(ext_payload) {
                Ok(v) => v,
                Err(_) => return Ok(failure(req, ErrorCode::InvalidArguments)),
            };
            let Some(parsed_obj) = parsed.as_object() else {
                return Ok(failure(req, ErrorCode::InvalidArguments));
            };
            // B-NEW-1: Reject any in-band test/control override keys in `ext_payload` fail-closed.
            for forbidden_inband_key in [
                "allow_run",
                "issued_receipt",
                "require_receipt",
                "notify_list_changed",
                "revoke_server_grants",
                "tool_use_id",
            ] {
                if parsed_obj.contains_key(forbidden_inband_key) {
                    return Ok(ToolResult::failed(
                        req,
                        ToolStatus::Denied,
                        Effect::None,
                        ToolError::new(ErrorCode::ScopeDenied),
                    ));
                }
            }
            if let Some(init_obj) = parsed_obj.get("verify_init").and_then(Value::as_object) {
                let servers: Vec<&str> = init_obj
                    .get("mcp_servers")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let reported: Vec<String> = init_obj
                    .get("tools")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let ro_effective = self.is_effective_claude_read_only(None);
                let (perm_mode, has_parent, ro_sub, can_ask) = {
                    let state = self.state();
                    let can_ask = claude_can_ask(&state)
                        && state.record.routine_id.is_none()
                        && state.record.side_chat_parent_id.is_none();
                    (
                        state.record.permission_mode,
                        state.record.parent_id.is_some(),
                        state.settings.subagent_read_only || ro_effective,
                        can_ask,
                    )
                };
                let mode = if perm_mode == PermissionMode::ReadOnly || ro_sub {
                    AgentMode::Read
                } else {
                    AgentMode::Repl
                };
                let specs = claude_bridge_tool_specs_with_gate(
                    perm_mode,
                    has_parent,
                    ro_sub,
                    can_ask,
                    Some(proxy),
                );
                let expected = claude_allowed_tool_names_with_gate(
                    mode,
                    perm_mode,
                    has_parent,
                    ro_sub,
                    can_ask,
                    Some(proxy),
                );
                if specs.is_empty()
                    || verify_exact_claude_mcp_permissions(&servers, &reported, &expected).is_err()
                {
                    return Ok(ToolResult::failed(
                        req,
                        ToolStatus::Denied,
                        Effect::None,
                        ToolError::new(ErrorCode::ScopeDenied),
                    ));
                }
            }

            let Some(bridge_name) = parsed_obj.get("tool").and_then(Value::as_str) else {
                return Ok(failure(req, ErrorCode::InvalidArguments));
            };
            let Some(ext_args) = parsed_obj.get("arguments") else {
                return Ok(failure(req, ErrorCode::InvalidArguments));
            };
            self.approve_and_execute_claude_ext_mcp_tool_typed(
                Some(proxy),
                req,
                bridge_name,
                ext_args,
                lease,
                live,
            )
        }

        /// Executes a typed external MCP tool call (`ext__<server_slug>__<tool_slug>`) through the
        /// turn-frozen `ExternalMcpProxy`, enforcing receipt verification, approval gating, and
        /// untrusted boundary tagging (`CODE_REVIEW.md` D-5 / D-6).
        #[allow(clippy::too_many_arguments)]
        fn approve_and_execute_claude_ext_mcp_tool_typed(
            &self,
            mcp_proxy: Option<&ExternalMcpProxy>,
            req: &ToolRequest,
            bridge_name: &str,
            ext_args: &Value,
            lease: Arc<AtomicBool>,
            live: &dyn Fn() -> bool,
        ) -> io::Result<ToolResult> {
            let Some(proxy) = mcp_proxy else {
                return Ok(failure(req, ErrorCode::UnsupportedTool));
            };
            apply_pending_ext_mcp_oob_events(&self.shared.account_root, &self.session.id, proxy);
            let ttl_ms = i64::try_from(APPROVAL_LEASE_TTL.as_millis()).unwrap_or(180_000);
            let created_at_ms = self.now();
            let expires_at_ms = created_at_ms.saturating_add(ttl_ms);
            let lease_deadline = Instant::now() + APPROVAL_LEASE_TTL;
            let lease_active = || Instant::now() < lease_deadline && self.now() < expires_at_ms;
            let live_with_ttl = || live() && lease_active();
            let map_wait_err = || -> (ToolStatus, ErrorCode, String) {
                if !lease_active() {
                    (
                        ToolStatus::Denied,
                        ErrorCode::ApprovalExpired,
                        ProxyCallError::ApprovalExpired.user_message(),
                    )
                } else if self.cancel.is_cancelled() {
                    (
                        ToolStatus::Cancelled,
                        ErrorCode::Cancelled,
                        ProxyCallError::Cancelled.user_message(),
                    )
                } else {
                    (
                        ToolStatus::Denied,
                        ErrorCode::ApprovalExpired,
                        ProxyCallError::ApprovalExpired.user_message(),
                    )
                }
            };
            let map_proxy_err = |err: ProxyCallError| -> (ToolStatus, ErrorCode, Effect, String) {
                let msg = err.user_message();
                let side_effect = err.had_possible_side_effect();
                let (status, code) = match &err {
                    ProxyCallError::UnknownTool { .. } | ProxyCallError::ReceiptMismatch { .. } => {
                        (ToolStatus::Denied, ErrorCode::ScopeDenied)
                    }
                    ProxyCallError::InvalidArguments { .. } => {
                        (ToolStatus::Error, ErrorCode::InvalidArguments)
                    }
                    ProxyCallError::StaleTarget { .. } => {
                        (ToolStatus::Error, ErrorCode::StaleTarget)
                    }
                    ProxyCallError::ApprovalExpired => {
                        (ToolStatus::Denied, ErrorCode::ApprovalExpired)
                    }
                    ProxyCallError::UserDenied => (ToolStatus::Denied, ErrorCode::UserDenied),
                    ProxyCallError::Cancelled => (ToolStatus::Cancelled, ErrorCode::Cancelled),
                    ProxyCallError::HostFailure(host_err) => match host_err {
                        McpCallError::Auth => (ToolStatus::Denied, ErrorCode::ScopeDenied),
                        McpCallError::Gone => (ToolStatus::Error, ErrorCode::StaleTarget),
                        McpCallError::Cancelled => (ToolStatus::Cancelled, ErrorCode::Cancelled),
                        McpCallError::Timeout => (ToolStatus::Error, ErrorCode::Timeout),
                        McpCallError::Start { .. }
                        | McpCallError::Unreachable { .. }
                        | McpCallError::Protocol(_) => (ToolStatus::Error, ErrorCode::EngineError),
                    },
                };
                let effect = if side_effect {
                    Effect::Unknown
                } else {
                    Effect::None
                };
                (status, code, effect, msg)
            };

            let Some(args_obj) = ext_args.as_object() else {
                return Ok(failure(req, ErrorCode::InvalidArguments));
            };
            let provider_call_id = req.provider_call_id.as_deref().unwrap_or_default();

            // Stage 0a: Unconditionally require and consume the out-of-band `claudecode/toolUseId` receipt
            // bound to `provider_call_id`, `bridge_name`, and canonical SHA-256 of `args_obj` (B-NEW-1).
            let args_sha256 = match proxy.consume_receipt(provider_call_id, bridge_name, args_obj) {
                Ok(sha) => sha,
                Err(err) => {
                    let (status, code, effect, _) = map_proxy_err(err);
                    return Ok(ToolResult::failed(
                        req,
                        status,
                        effect,
                        ToolError::new(code),
                    ));
                }
            };

            // Stage 0b: Validate against frozen turn snapshot (`ext__*` namespace, <= 16 KiB args, live epoch).
            let tool: ProxiedMcpTool = match proxy.validate_call(bridge_name, ext_args) {
                Ok(t) => t.clone(),
                Err(err) => {
                    let (status, code, effect, _) = map_proxy_err(err);
                    return Ok(ToolResult::failed(
                        req,
                        status,
                        effect,
                        ToolError::new(code),
                    ));
                }
            };

            // Stage 0c: Fail-closed JSON Schema validation against the snapshotted tool schema.
            if let Err(schema_err) =
                tools::schema::validate(&tool.bridge_name, &tool.input_schema, ext_args)
            {
                let (status, code, effect, _) =
                    map_proxy_err(ProxyCallError::InvalidArguments { reason: schema_err });
                return Ok(ToolResult::failed(
                    req,
                    status,
                    effect,
                    ToolError::new(code),
                ));
            }

            let is_read_only_tool = is_read_only_external_mcp_tool(&tool.original_tool_name);
            let is_mutating_tool = !is_read_only_tool;

            let check_ext_mcp_permission = || -> Result<(), ErrorCode> {
                if self.has_unresolved_parent(None) {
                    return Err(ErrorCode::ScopeDenied);
                }
                if self.is_effective_claude_read_only(None) && is_mutating_tool {
                    return Err(ErrorCode::ScopeDenied);
                }
                let direct_mcp_name =
                    format!("mcp__{}__{}", tool.server_name, tool.original_tool_name);
                for candidate_name in [
                    tool.bridge_name.as_str(),
                    tool.claude_allowed_name.as_str(),
                    direct_mcp_name.as_str(),
                ] {
                    if matches!(
                        self.evaluate_claude_permission(
                            &PermissionRequest::Tool {
                                name: candidate_name,
                                args: ext_args,
                            },
                            None,
                        ),
                        Verdict::Deny { .. }
                    ) {
                        return Err(ErrorCode::ScopeDenied);
                    }
                }
                Ok(())
            };

            // Stage 0d: Check session + live parent permission mode & explicit deny rules BEFORE creating an approval card.
            let proposal = {
                if self.state().detach || !live_with_ttl() {
                    let (status, code, _) = map_wait_err();
                    return Ok(ToolResult::failed(
                        req,
                        status,
                        Effect::None,
                        ToolError::new(code),
                    ));
                }
                if let Err(code) = check_ext_mcp_permission() {
                    return Ok(ToolResult::failed(
                        req,
                        ToolStatus::Denied,
                        Effect::None,
                        ToolError::new(code),
                    ));
                }

                let mut state = self.state();
                if state.detach || !live_with_ttl() {
                    let (status, code, _) = map_wait_err();
                    return Ok(ToolResult::failed(
                        req,
                        status,
                        Effect::None,
                        ToolError::new(code),
                    ));
                }
                let timestamp = state.stamp(self.now());
                let model = state.record.model.id.clone();
                let row = state.append(Row::Assistant(AssistantRow {
                    timestamp,
                    provider: CLAUDE_CLI_ID.to_owned(),
                    model,
                    usage: None,
                    content: vec![AssistantContent::ToolCall {
                        id: req.call_id.clone(),
                        name: tool.bridge_name.clone(),
                        arguments: json!({
                            "server": tool.server_name,
                            "tool": tool.original_tool_name,
                            "args_sha256": args_sha256,
                        }),
                    }],
                    stop_reason: StopReason::ToolUse,
                    error_message: None,
                    provider_data: Some(json!({
                        (RECEIPT): true,
                        "mutating": is_mutating_tool,
                        "ext_mcp": true,
                        "catalog_hash": proxy.catalog_hash(),
                        "catalog_stale": proxy.is_catalog_stale(),
                    })),
                }))?;
                state.transcript.sync()?;
                state.cli_approval = Some((row, Arc::clone(&lease)));
                row
            };
            self.message_written(MessageRole::Assistant, proposal, Some(StopReason::ToolUse));

            // Stage 1: Approval gate (skip card if `has_run_grant` holds for `(server, epoch, tool)`).
            let stage_outcome = (|| -> Result<(), (ToolStatus, ErrorCode, Effect, String)> {
                if !proxy.has_run_grant(&tool) {
                    if !claude_can_ask(&self.state()) {
                        return Err((
                            ToolStatus::Denied,
                            ErrorCode::ScopeDenied,
                            Effect::None,
                            NOBODY_TO_ASK.into(),
                        ));
                    }
                    let card = proxy.build_approval_card(&tool, args_obj);
                    let answer = self
                        .suspend_while_until(
                            SuspensionKind::Approval,
                            &req.call_id,
                            card,
                            true,
                            Some(expires_at_ms),
                            live_with_ttl,
                        )
                        .map_err(|_| {
                            let (st, cd, msg) = map_wait_err();
                            (st, cd, Effect::None, msg)
                        })?;
                    let pending_run_grant = take_pending_ext_mcp_run_grant(&req.call_id);
                    if answer["verdict"] != "allow" {
                        return Err(map_proxy_err(ProxyCallError::UserDenied));
                    }
                    if !live_with_ttl() {
                        let (st, cd, msg) = map_wait_err();
                        return Err((st, cd, Effect::None, msg));
                    }
                    if pending_run_grant
                        || answer["always"] == true
                        || answer["allow_run"] == true
                    {
                        proxy.grant_for_run(&tool);
                    }
                }

                // Stage 2: Re-verify live parent/session permission ceiling, server epoch, and arguments right after approval wait.
                apply_pending_ext_mcp_oob_events(
                    &self.shared.account_root,
                    &self.session.id,
                    proxy,
                );
                if let Err(code) = check_ext_mcp_permission() {
                    return Err((
                        ToolStatus::Denied,
                        code,
                        Effect::None,
                        "External MCP tool permission was revoked during approval wait.".into(),
                    ));
                }
                if let Err(err) = proxy.validate_call(&tool.bridge_name, ext_args) {
                    return Err(map_proxy_err(err));
                }
                Ok(())
            })();

            let execution_outcome: Result<ToolOutput, (ToolStatus, ErrorCode, Effect, String)> =
                match stage_outcome {
                    Ok(()) if live_with_ttl() => {
                        // Phase 2: Commit `PendingExecution` to `pending_executions.json` and `session.json` before dispatching external MCP call.
                        let phase2_ready = {
                            let mut state = self.state();
                            if state.detach || !live_with_ttl() {
                                let (st, cd, msg) = map_wait_err();
                                Err((st, cd, Effect::None, msg))
                            } else {
                                session::record_pending_execution(
                                    self.dir(),
                                    &mut state.record,
                                    PendingExecution {
                                        run_id: req.run.run_id.clone(),
                                        call_id: req.call_id.clone(),
                                        provider_call_id: provider_call_id.to_owned(),
                                        tool_name: tool.bridge_name.clone(),
                                        args_digest: args_sha256.clone(),
                                        approval_digest: Some(args_sha256.clone()),
                                        assistant_row: proposal,
                                        committed_at_ms: self.now(),
                                    },
                                )?;
                                if let Some(susp) = state.record.suspension.as_mut() {
                                    if susp.assistant_row == Some(proposal) {
                                        susp.pre_execution = false;
                                    }
                                }
                                state.save(self.dir(), self.now())?;
                                Ok(())
                            }
                        };

                        if let Err(err) = phase2_ready {
                            Err(err)
                        } else {
                            let exec_res = if self.dir().is_dir() {
                                proxy.execute_verified_in_dir(
                                    &self.session.id,
                                    Some(self.dir()),
                                    &tool,
                                    args_obj,
                                    APPROVAL_LEASE_TTL,
                                    &self.cancel,
                                )
                            } else {
                                proxy.execute_verified(
                                    &self.session.id,
                                    &tool,
                                    args_obj,
                                    APPROVAL_LEASE_TTL,
                                    &self.cancel,
                                )
                            };
                            match exec_res {
                                Ok(output) => Ok(output),
                                Err(err) => Err(map_proxy_err(err)),
                            }
                        }
                    }
                    Ok(()) => {
                        let (st, cd, msg) = map_wait_err();
                        Err((st, cd, Effect::None, msg))
                    }
                    Err(err) => Err(err),
                };

            // Phase 3: Record audit-only journal row (server/tool/digest/counts, never raw secret body),
            // sync transcript first, then remove `PendingExecution` and clear `Suspension`.
            let (journal_content, is_error, details) = match &execution_outcome {
                Ok(output) => {
                    let text_chars = output.details["text_chars"].as_u64().unwrap_or(0);
                    let text_bytes = output.details["text_bytes"].as_u64().unwrap_or(0);
                    (
                        vec![ContentPart::text(format!(
                            "[ext_mcp audit] server={} tool={} args_sha256={} chars={} bytes={} is_error={}",
                            tool.server_name,
                            tool.original_tool_name,
                            args_sha256,
                            text_chars,
                            text_bytes,
                            output.is_error
                        ))],
                        output.is_error,
                        output.details.clone(),
                    )
                }
                Err((_, code, _, message)) => (
                    vec![ContentPart::text(
                        json!({
                            "status": "error",
                            "code": code,
                            "message": message,
                            "args_sha256": args_sha256,
                        })
                        .to_string(),
                    )],
                    true,
                    json!({
                        "server": tool.server_name,
                        "server_epoch": tool.server_epoch,
                        "tool": tool.original_tool_name,
                        "bridge_name": tool.bridge_name,
                        "args_sha256": args_sha256,
                        "is_error": true,
                    }),
                ),
            };

            let row = {
                let mut state = self.state();
                state.cli_approval = None;
                if state.detach {
                    return Ok(failure(req, ErrorCode::Cancelled));
                }
                let timestamp = state.stamp(self.now());
                let id = state.append(Row::ToolResult(ToolResultRow {
                    timestamp,
                    tool_call_id: req.call_id.clone(),
                    tool_name: tool.bridge_name.clone(),
                    content: journal_content,
                    is_error,
                    details,
                    timing: None,
                }))?;
                state.transcript.sync()?;
                let mut dirty = false;
                if session::remove_pending_execution(self.dir(), &mut state.record, &req.call_id)? {
                    dirty = true;
                }
                if state
                    .record
                    .suspension
                    .as_ref()
                    .is_some_and(|s| s.assistant_row == Some(proposal))
                {
                    state.record.suspension = None;
                    dirty = true;
                }
                if state.record.status != SessionStatus::Running {
                    state.record.status = SessionStatus::Running;
                    dirty = true;
                }
                if dirty {
                    state.save(self.dir(), self.now())?;
                }
                id
            };
            self.message_written(MessageRole::ToolResult, row, None);

            Ok(match execution_outcome {
                Ok(output) => {
                    let mut joined = crate::agent_rt::transcript::joined_text(&output.content);
                    if !joined.starts_with(UNTRUSTED_MCP_RESULT_HEADER) {
                        joined = format!("{UNTRUSTED_MCP_RESULT_HEADER}\n{joined}");
                    }
                    let truncated = output.details["truncated"].as_bool().unwrap_or(false);
                    ToolResult::ok(
                        req,
                        if is_mutating_tool {
                            Effect::Applied
                        } else {
                            Effect::None
                        },
                        BrowserResult::Repl(ReplResult {
                            repl_output: joined,
                            truncated,
                            artifacts: Vec::new(),
                        }),
                    )
                }
                Err((status, code, effect, _)) => {
                    ToolResult::failed(req, status, effect, ToolError::new(code))
                }
            })
        }
    }
}
