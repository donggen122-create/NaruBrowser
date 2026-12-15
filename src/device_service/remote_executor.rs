//! Approval-gated remote command queue executor with binary Authenticode integrity hooks,
//! 120-second claim leases, 7-day offline retention constants, and idempotent completion.

use crate::integrity::authenticode::{SignaturePolicy, SignatureStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    time::{Duration, Instant},
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::Url;

/// Server-side offline retention window for queued remote commands (7 days).
pub const COMMAND_RETENTION_SECONDS: u64 = 7 * 24 * 60 * 60;

/// Claim lease duration granted by `POST /commands/claim` (120 seconds).
pub const LEASE_SECONDS: u64 = 120;

/// Default background poll cadence when connected.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Maximum number of completed or cancelled command records retained in memory.
pub const MAX_HISTORY: usize = 256;

const MAX_PROMPT_CHARS: usize = 8_192;
const MAX_SENDER_LABEL_CHARS: usize = 80;
const MAX_ACTIVE_CLAIMS: usize = 256;
const MAX_COMPLETED_CLAIMS: usize = MAX_HISTORY;
const MAX_CANCELLED_COMMANDS: usize = MAX_HISTORY;
const TERMINAL_HISTORY_TTL: Duration = Duration::from_secs(COMMAND_RETENTION_SECONDS);

fn has_forbidden_format_or_control(text: &str, allow_newlines_and_tabs: bool) -> bool {
    text.chars().any(|ch| {
        let bad_ctrl = if allow_newlines_and_tabs {
            ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')
        } else {
            ch.is_control()
        };
        bad_ctrl || ch.general_category() == GeneralCategory::Format
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteCommandPayload {
    OpenUrl {
        url: String,
        #[serde(default)]
        profile_id: Option<String>,
    },
    DeviceInfo {},
    CountText {
        text: String,
    },
    ShareLink {
        url: String,
    },
    RunPrompt {
        prompt: String,
        #[serde(default)]
        project_id: Option<String>,
        permission_mode: String,
    },
}

impl RemoteCommandPayload {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::OpenUrl { .. } => "open_url",
            Self::DeviceInfo {} => "device_info",
            Self::CountText { .. } => "count_text",
            Self::ShareLink { .. } => "share_link",
            Self::RunPrompt { .. } => "run_prompt",
        }
    }

    /// Enforces strict field bounds, URL hygiene, and anti-escalation (`full-access` forbidden).
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::OpenUrl { url, profile_id } => {
                if !is_safe_remote_http_url(url) {
                    return Err("invalid_remote_url");
                }
                if let Some(pid) = profile_id {
                    if !super::valid_id(pid) {
                        return Err("invalid_profile_id");
                    }
                }
                Ok(())
            }
            Self::DeviceInfo {} => Ok(()),
            Self::CountText { text } => {
                if text.encode_utf16().count() > 4_096
                    || has_forbidden_format_or_control(text, true)
                {
                    return Err("invalid_text");
                }
                Ok(())
            }
            Self::ShareLink { url } => {
                if !is_safe_remote_http_url(url) {
                    return Err("invalid_remote_url");
                }
                Ok(())
            }
            Self::RunPrompt {
                prompt,
                project_id,
                permission_mode,
            } => {
                let char_count = prompt.chars().count();
                if prompt.trim().is_empty()
                    || char_count > MAX_PROMPT_CHARS
                    || has_forbidden_format_or_control(prompt, true)
                {
                    return Err("invalid_prompt");
                }
                if let Some(pid) = project_id {
                    if !super::valid_id(pid) {
                        return Err("invalid_project_id");
                    }
                }
                // Remote commands can NEVER request `full-access` unattended execution.
                if !matches!(permission_mode.as_str(), "read-only" | "guard") {
                    return Err("forbidden_permission_mode");
                }
                Ok(())
            }
        }
    }

    pub fn display_body(&self) -> String {
        match self {
            Self::OpenUrl { url, .. } | Self::ShareLink { url } => url.clone(),
            Self::DeviceInfo {} => "device_info".to_owned(),
            Self::CountText { text } => text.clone(),
            Self::RunPrompt { prompt, .. } => prompt.clone(),
        }
    }

    pub fn target_profile(&self) -> Option<&str> {
        match self {
            Self::OpenUrl { profile_id, .. } => profile_id.as_deref(),
            _ => None,
        }
    }
}

/// Immutable approval card snapshot presented to the receiving user before any execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteApprovalCard {
    pub command_id: String,
    pub claim_id: String,
    pub sender_device_label: String,
    pub target_profile_id: Option<String>,
    pub kind: &'static str,
    pub full_text_or_url: String,
    pub lease_expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimState {
    PendingApproval,
    Completed(Value),
    CancelledBySender,
}

#[derive(Debug, Clone)]
pub struct ClaimedCommand {
    pub command_id: String,
    pub claim_id: String,
    pub sender_device_label: String,
    pub payload: RemoteCommandPayload,
    pub claimed_at: Instant,
    pub lease_expires_at: Instant,
    pub state: ClaimState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteExecutorError {
    InvalidIdentifier,
    InvalidSenderLabel,
    UnsupportedPayload(&'static str),
    IntegrityCheckFailed(SignatureStatus),
    UnknownCommand,
    CancelledBySender,
}

struct CompletedClaimRecord {
    command_id: String,
    result: Value,
    recorded_at: Instant,
}

pub struct RemoteExecutor {
    poll_interval: Duration,
    active_claims: HashMap<String, ClaimedCommand>,
    completed_claims: HashMap<String, CompletedClaimRecord>,
    completed_order: VecDeque<String>,
    completed_commands: HashMap<String, Instant>,
    cancelled_commands: HashMap<String, Instant>,
    cancelled_order: VecDeque<String>,
}

impl Default for RemoteExecutor {
    fn default() -> Self {
        Self::new(DEFAULT_POLL_INTERVAL)
    }
}

impl RemoteExecutor {
    pub fn new(poll_interval: Duration) -> Self {
        Self {
            poll_interval: poll_interval.max(Duration::from_millis(250)),
            active_claims: HashMap::new(),
            completed_claims: HashMap::new(),
            completed_order: VecDeque::new(),
            completed_commands: HashMap::new(),
            cancelled_commands: HashMap::new(),
            cancelled_order: VecDeque::new(),
        }
    }

    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    pub fn active_claim_count(&self) -> usize {
        self.active_claims.len()
    }

    fn evict_stale(&mut self, now: Instant) {
        self.active_claims
            .retain(|_, cmd| now.saturating_duration_since(cmd.claimed_at) < TERMINAL_HISTORY_TTL);

        while let Some(front) = self.completed_order.front() {
            let expired = self.completed_claims.get(front).is_none_or(|rec| {
                now.saturating_duration_since(rec.recorded_at) >= TERMINAL_HISTORY_TTL
            });
            if expired || self.completed_claims.len() > MAX_COMPLETED_CLAIMS {
                if let Some(old_claim_id) = self.completed_order.pop_front() {
                    if let Some(removed) = self.completed_claims.remove(&old_claim_id) {
                        self.completed_commands.remove(&removed.command_id);
                    }
                }
            } else {
                break;
            }
        }

        while let Some(front) = self.cancelled_order.front() {
            let expired = self.cancelled_commands.get(front).is_none_or(|&ts| {
                now.saturating_duration_since(ts) >= TERMINAL_HISTORY_TTL
            });
            if expired || self.cancelled_commands.len() > MAX_CANCELLED_COMMANDS {
                if let Some(old_cmd_id) = self.cancelled_order.pop_front() {
                    self.cancelled_commands.remove(&old_cmd_id);
                }
            } else {
                break;
            }
        }
    }

    fn record_completed(&mut self, command_id: &str, claim_id: &str, result: Value, now: Instant) {
        self.evict_stale(now);
        if self.completed_claims.len() >= MAX_COMPLETED_CLAIMS
            && !self.completed_claims.contains_key(claim_id)
        {
            if let Some(oldest) = self.completed_order.pop_front() {
                if let Some(removed) = self.completed_claims.remove(&oldest) {
                    self.completed_commands.remove(&removed.command_id);
                }
            }
        }
        if !self.completed_claims.contains_key(claim_id) {
            self.completed_order.push_back(claim_id.to_owned());
        }
        self.completed_commands.insert(command_id.to_owned(), now);
        self.completed_claims.insert(
            claim_id.to_owned(),
            CompletedClaimRecord {
                command_id: command_id.to_owned(),
                result,
                recorded_at: now,
            },
        );
    }

    fn record_cancelled(&mut self, command_id: &str, now: Instant) {
        self.evict_stale(now);
        if self.cancelled_commands.len() >= MAX_CANCELLED_COMMANDS
            && !self.cancelled_commands.contains_key(command_id)
        {
            if let Some(oldest) = self.cancelled_order.pop_front() {
                self.cancelled_commands.remove(&oldest);
            }
        }
        if !self.cancelled_commands.contains_key(command_id) {
            self.cancelled_order.push_back(command_id.to_owned());
        }
        self.cancelled_commands.insert(command_id.to_owned(), now);
    }

    /// Returns the immutable approval card if `command_id` is currently staged in
    /// `PendingApproval` state with a non-expired monotonic lease. Side-effect free.
    pub fn pending_card(&mut self, command_id: &str, now: Instant) -> Option<RemoteApprovalCard> {
        self.evict_stale(now);
        let entry = self.active_claims.get(command_id)?;
        if !matches!(entry.state, ClaimState::PendingApproval) || now >= entry.lease_expires_at {
            return None;
        }
        Some(RemoteApprovalCard {
            command_id: entry.command_id.clone(),
            claim_id: entry.claim_id.clone(),
            sender_device_label: entry.sender_device_label.clone(),
            target_profile_id: entry.payload.target_profile().map(str::to_owned),
            kind: entry.payload.kind_name(),
            full_text_or_url: entry.payload.display_body(),
            lease_expires_at: entry.lease_expires_at,
        })
    }

    pub(crate) fn is_cancelled(&mut self, command_id: &str, now: Instant) -> bool {
        self.evict_stale(now);
        self.cancelled_commands.contains_key(command_id)
            || self
                .active_claims
                .get(command_id)
                .is_some_and(|e| matches!(e.state, ClaimState::CancelledBySender))
    }

    /// Validates an incoming claimed command and builds the mandatory user approval card.
    /// Duplicate `claim_id` or already-cancelled/completed `command_id` submissions are
    /// rejected without re-queuing, and malformed payloads are never cached (`A-M6`).
    pub fn stage_claimed_command(
        &mut self,
        command_id: &str,
        claim_id: &str,
        sender_device_label: &str,
        raw_payload: &Value,
        now: Instant,
    ) -> Result<RemoteApprovalCard, (RemoteExecutorError, Value)> {
        self.stage_claimed_command_with_lease(
            command_id,
            claim_id,
            sender_device_label,
            raw_payload,
            LEASE_SECONDS,
            now,
        )
    }

    /// Validates an incoming claimed command with a server-reported remaining lease
    /// clamped to `1..=LEASE_SECONDS` (monotonic shortening only, never extending).
    pub fn stage_claimed_command_with_lease(
        &mut self,
        command_id: &str,
        claim_id: &str,
        sender_device_label: &str,
        raw_payload: &Value,
        lease_secs: u64,
        now: Instant,
    ) -> Result<RemoteApprovalCard, (RemoteExecutorError, Value)> {
        self.evict_stale(now);
        if !super::valid_id(command_id) || !super::valid_id(claim_id) {
            return Err((
                RemoteExecutorError::InvalidIdentifier,
                rejected_payload("unsupported"),
            ));
        }
        let clean_sender = sender_device_label.trim();
        if clean_sender.is_empty()
            || clean_sender.chars().count() > MAX_SENDER_LABEL_CHARS
            || has_forbidden_format_or_control(clean_sender, false)
        {
            return Err((
                RemoteExecutorError::InvalidSenderLabel,
                rejected_payload("unsupported"),
            ));
        }

        if let Some(cached) = self.completed_claims.get(claim_id) {
            return Err((
                RemoteExecutorError::UnsupportedPayload("duplicate_completed_claim"),
                cached.result.clone(),
            ));
        }
        if self.cancelled_commands.contains_key(command_id)
            || self
                .active_claims
                .get(command_id)
                .is_some_and(|e| matches!(e.state, ClaimState::CancelledBySender))
        {
            return Err((
                RemoteExecutorError::CancelledBySender,
                rejected_payload("cancelled"),
            ));
        }
        if self.completed_commands.contains_key(command_id) {
            return Err((
                RemoteExecutorError::UnsupportedPayload("duplicate_completed_command"),
                rejected_payload("unsupported"),
            ));
        }

        // Reject malformed/invalid payloads immediately WITHOUT inserting into `completed_claims`!
        let payload: RemoteCommandPayload = match serde_json::from_value(raw_payload.clone()) {
            Ok(parsed) => parsed,
            Err(_) => {
                return Err((
                    RemoteExecutorError::UnsupportedPayload("malformed_payload"),
                    rejected_payload("unsupported"),
                ));
            }
        };
        if let Err(reason) = payload.validate() {
            return Err((
                RemoteExecutorError::UnsupportedPayload(reason),
                rejected_payload("unsupported"),
            ));
        }

        let effective_lease = lease_secs.clamp(1, LEASE_SECONDS);
        let requested_expires_at = now + Duration::from_secs(effective_lease);

        if let Some(existing) = self.active_claims.get_mut(command_id) {
            if existing.claim_id == claim_id && matches!(existing.state, ClaimState::PendingApproval)
            {
                if existing.payload != payload || existing.sender_device_label != clean_sender {
                    return Err((
                        RemoteExecutorError::UnsupportedPayload("payload_mismatch"),
                        rejected_payload("unsupported"),
                    ));
                }
                // Re-staging the same active claim can shorten the monotonic lease, never extend it.
                existing.lease_expires_at = existing.lease_expires_at.min(requested_expires_at);
                return Ok(RemoteApprovalCard {
                    command_id: existing.command_id.clone(),
                    claim_id: existing.claim_id.clone(),
                    sender_device_label: existing.sender_device_label.clone(),
                    target_profile_id: existing.payload.target_profile().map(str::to_owned),
                    kind: existing.payload.kind_name(),
                    full_text_or_url: existing.payload.display_body(),
                    lease_expires_at: existing.lease_expires_at,
                });
            }
        }

        if !self.active_claims.contains_key(command_id)
            && self.active_claims.len() >= MAX_ACTIVE_CLAIMS
        {
            // Evict expired pending claims first before rejecting on capacity.
            self.active_claims.retain(|_, e| now < e.lease_expires_at);
            if self.active_claims.len() >= MAX_ACTIVE_CLAIMS {
                return Err((
                    RemoteExecutorError::UnsupportedPayload("active_queue_full"),
                    rejected_payload("busy"),
                ));
            }
        }

        let card = RemoteApprovalCard {
            command_id: command_id.to_owned(),
            claim_id: claim_id.to_owned(),
            sender_device_label: clean_sender.to_owned(),
            target_profile_id: payload.target_profile().map(str::to_owned),
            kind: payload.kind_name(),
            full_text_or_url: payload.display_body(),
            lease_expires_at: requested_expires_at,
        };

        self.active_claims.insert(
            command_id.to_owned(),
            ClaimedCommand {
                command_id: command_id.to_owned(),
                claim_id: claim_id.to_owned(),
                sender_device_label: clean_sender.to_owned(),
                payload,
                claimed_at: now,
                lease_expires_at: requested_expires_at,
                state: ClaimState::PendingApproval,
            },
        );
        Ok(card)
    }

    /// Marks a command as cancelled by its sender (even if out-of-order before staging)
    /// so subsequent staging or approval can never execute it (`A-M6`).
    pub fn cancel_from_sender(&mut self, command_id: &str) -> bool {
        self.cancel_from_sender_at(command_id, Instant::now())
    }

    pub fn cancel_from_sender_at(&mut self, command_id: &str, now: Instant) -> bool {
        if !super::valid_id(command_id) {
            return false;
        }
        self.record_cancelled(command_id, now);
        if let Some(entry) = self.active_claims.get_mut(command_id) {
            entry.state = ClaimState::CancelledBySender;
            true
        } else {
            false
        }
    }

    /// Resolves user approval/denial or 120s lease expiry, pins and verifies bundled binary
    /// Authenticode integrity fail-closed before any state or cache lookup when `binary_check`
    /// is provided, and guarantees idempotent single-shot execution.
    pub fn resolve_approval<F>(
        &mut self,
        command_id: &str,
        claim_id: &str,
        user_approved: bool,
        now: Instant,
        binary_check: Option<(&Path, SignaturePolicy<'_>)>,
        runner: F,
    ) -> Result<Value, RemoteExecutorError>
    where
        F: FnOnce(&RemoteCommandPayload) -> Value,
    {
        // Pre-execution binary Authenticode integrity gate (`WinVerifyTrust`) runs FIRST
        // (fail-closed before state lookup or idempotent cache return), holding
        // `VerifiedBinaryGuard` (`FILE_SHARE_READ` exclusively) across `runner` (`A-M3`).
        #[cfg(windows)]
        let _verified_binary = if let Some((bin_path, policy)) = binary_check {
            Some(
                crate::integrity::authenticode::check_and_pin_binary(bin_path, policy)
                    .map_err(RemoteExecutorError::IntegrityCheckFailed)?,
            )
        } else {
            None
        };
        #[cfg(not(windows))]
        let _ = binary_check;

        self.evict_stale(now);
        if let Some(cached) = self.completed_claims.get(claim_id) {
            return Ok(cached.result.clone());
        }
        if self.cancelled_commands.contains_key(command_id) {
            self.active_claims.remove(command_id);
            return Err(RemoteExecutorError::CancelledBySender);
        }

        let Some(entry) = self.active_claims.get_mut(command_id) else {
            return Err(RemoteExecutorError::UnknownCommand);
        };
        if entry.claim_id != claim_id {
            return Err(RemoteExecutorError::InvalidIdentifier);
        }

        match &entry.state {
            ClaimState::Completed(done) => return Ok(done.clone()),
            ClaimState::CancelledBySender => {
                self.active_claims.remove(command_id);
                return Err(RemoteExecutorError::CancelledBySender);
            }
            ClaimState::PendingApproval => {}
        }

        // Lease expiration or explicit recipient denial -> zero side effects!
        if !user_approved || now >= entry.lease_expires_at {
            let reply = rejected_payload("user");
            self.active_claims.remove(command_id);
            self.record_completed(command_id, claim_id, reply.clone(), now);
            return Ok(reply);
        }

        let payload_snapshot = entry.payload.clone();
        let outcome = runner(&payload_snapshot);
        self.active_claims.remove(command_id);
        self.record_completed(command_id, claim_id, outcome.clone(), now);
        Ok(outcome)
    }
}

pub fn rejected_payload(reason: &'static str) -> Value {
    json!({
        "outcome": "rejected",
        "reason": reason,
    })
}

pub(crate) fn is_safe_remote_http_url(link: &str) -> bool {
    if link.encode_utf16().count() > 4_096
        || link.chars().any(|ch| {
            ch == '\\'
                || ch.is_whitespace()
                || ch.is_control()
                || ch.general_category() == GeneralCategory::Format
        })
    {
        return false;
    }
    let Some((scheme, rest)) = link.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !authority.is_empty()
        && !authority.contains('@')
        && Url::parse(link)
            .is_ok_and(|url| url.has_host() && url.username().is_empty() && url.password().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn remote_executor_requires_approval_enforces_120s_lease_and_is_idempotent() {
        let mut exec = RemoteExecutor::default();
        let t0 = Instant::now();
        let raw = json!({
            "kind": "open_url",
            "url": "https://docs.example.com/report",
            "profile_id": "work_profile"
        });
        let card = exec
            .stage_claimed_command("cmd-1", "claim-1", "Home Desktop PC", &raw, t0)
            .expect("stage valid open_url command");
        assert_eq!(card.sender_device_label, "Home Desktop PC");
        assert_eq!(card.target_profile_id.as_deref(), Some("work_profile"));
        assert_eq!(card.full_text_or_url, "https://docs.example.com/report");

        let runs = AtomicUsize::new(0);
        let result = exec
            .resolve_approval("cmd-1", "claim-1", true, t0 + Duration::from_secs(10), None, |_| {
                runs.fetch_add(1, Ordering::SeqCst);
                json!({"outcome": "completed", "kind": "share_link"})
            })
            .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(result["outcome"], "completed");

        // Duplicate completion with the same `claim_id` returns cached result without re-running!
        let dup = exec
            .resolve_approval("cmd-1", "claim-1", true, t0 + Duration::from_secs(11), None, |_| {
                runs.fetch_add(1, Ordering::SeqCst);
                json!({"outcome": "completed", "kind": "share_link"})
            })
            .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(dup, result);

        // Lease expiry at 120s -> zero side effects + rejected outcome
        let _card2 = exec
            .stage_claimed_command("cmd-2", "claim-2", "Laptop", &raw, t0)
            .unwrap();
        let expired = exec
            .resolve_approval(
                "cmd-2",
                "claim-2",
                true,
                t0 + Duration::from_secs(LEASE_SECONDS),
                None,
                |_| {
                    runs.fetch_add(1, Ordering::SeqCst);
                    json!({"outcome": "completed"})
                },
            )
            .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(expired, json!({"outcome": "rejected", "reason": "user"}));
    }

    #[test]
    fn remote_executor_blocks_full_access_escalation_sender_cancel_and_unsigned_release_gate() {
        let mut exec = RemoteExecutor::default();
        let t0 = Instant::now();

        // 1. `full-access` permission escalation attempt must be rejected immediately!
        let escalated = json!({
            "kind": "run_prompt",
            "prompt": "Summarize tabs",
            "permission_mode": "full-access"
        });
        let (err, reply) = exec
            .stage_claimed_command("cmd-esc", "claim-esc", "Phone", &escalated, t0)
            .unwrap_err();
        assert_eq!(
            err,
            RemoteExecutorError::UnsupportedPayload("forbidden_permission_mode")
        );
        assert_eq!(reply, json!({"outcome": "rejected", "reason": "unsupported"}));

        // 2. Sender cancellation prevents execution even if recipient clicks approve
        let guard_prompt = json!({
            "kind": "run_prompt",
            "prompt": "Check release status",
            "permission_mode": "guard"
        });
        exec.stage_claimed_command("cmd-cancel", "claim-cancel", "Laptop", &guard_prompt, t0)
            .unwrap();
        assert!(exec.cancel_from_sender("cmd-cancel"));
        let ran = AtomicUsize::new(0);
        assert_eq!(
            exec.resolve_approval("cmd-cancel", "claim-cancel", true, t0, None, |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                json!({"outcome": "completed"})
            })
            .unwrap_err(),
            RemoteExecutorError::CancelledBySender
        );
        assert_eq!(ran.load(Ordering::SeqCst), 0);

        // 3. Binary Authenticode gate blocks unsigned helper when `SignaturePolicy::release` is active
        #[cfg(windows)]
        {
            exec.stage_claimed_command("cmd-sig", "claim-sig", "Laptop", &guard_prompt, t0)
                .unwrap();
            let unsigned_self = std::env::current_exe().unwrap();
            let gate_err = exec
                .resolve_approval(
                    "cmd-sig",
                    "claim-sig",
                    true,
                    t0,
                    Some((&unsigned_self, SignaturePolicy::release(None))),
                    |_| {
                        ran.fetch_add(1, Ordering::SeqCst);
                        json!({"outcome": "completed"})
                    },
                )
                .unwrap_err();
            assert!(matches!(
                gate_err,
                RemoteExecutorError::IntegrityCheckFailed(SignatureStatus::Unsigned)
            ));
            assert_eq!(ran.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn remote_executor_blocks_bidi_spoofing_pre_stage_cancel_restaging_and_bounds_cache() {
        let mut exec = RemoteExecutor::default();
        let t0 = Instant::now();
        let ok_payload = json!({ "kind": "device_info" });

        // 1. BiDi override (`U+202E`) rejected in `sender_device_label`, `prompt`, and `text`!
        assert_eq!(
            exec.stage_claimed_command(
                "cmd-bidi-1",
                "claim-bidi-1",
                "Trusted\u{202E}PC",
                &ok_payload,
                t0
            )
            .unwrap_err()
            .0,
            RemoteExecutorError::InvalidSenderLabel
        );
        assert!(exec
            .stage_claimed_command(
                "cmd-bidi-2",
                "claim-bidi-2",
                "Laptop",
                &json!({"kind": "run_prompt", "prompt": "Read \u{202E}safe.txt", "permission_mode": "read-only"}),
                t0
            )
            .is_err());
        assert!(exec
            .stage_claimed_command(
                "cmd-bidi-3",
                "claim-bidi-3",
                "Laptop",
                &json!({"kind": "count_text", "text": "abc\u{2066}def"}),
                t0
            )
            .is_err());

        // 2. Malformed payloads NEVER grow `completed_claims`!
        for i in 0..16 {
            let _ = exec.stage_claimed_command(
                &format!("cmd-mal-{i}"),
                &format!("claim-mal-{i}"),
                "Laptop",
                &json!({"kind": "unknown_evil_kind"}),
                t0,
            );
        }
        assert_eq!(exec.completed_claims.len(), 0);

        // 3. Out-of-order `cancel_from_sender` arriving BEFORE `stage_claimed_command` blocks staging,
        // and re-claiming an active cancelled command with a new `claim_id` NEVER clears cancellation!
        assert!(!exec.cancel_from_sender_at("cmd-pre-cancel", t0));
        assert_eq!(
            exec.stage_claimed_command("cmd-pre-cancel", "claim-pc-1", "Laptop", &ok_payload, t0)
                .unwrap_err()
                .0,
            RemoteExecutorError::CancelledBySender
        );

        exec.stage_claimed_command("cmd-reclaim", "claim-rc-1", "Laptop", &ok_payload, t0)
            .unwrap();
        assert!(exec.cancel_from_sender_at("cmd-reclaim", t0));
        assert_eq!(
            exec.stage_claimed_command("cmd-reclaim", "claim-rc-2", "Laptop", &ok_payload, t0)
                .unwrap_err()
                .0,
            RemoteExecutorError::CancelledBySender
        );

        // 4. `completed_claims` and `cancelled_commands` are strictly bounded to `MAX_HISTORY` (256).
        for i in 0..(MAX_HISTORY + 20) {
            let cid = format!("cmd-cap-{i}");
            let clid = format!("claim-cap-{i}");
            exec.stage_claimed_command(&cid, &clid, "Laptop", &ok_payload, t0)
                .unwrap();
            exec.resolve_approval(&cid, &clid, false, t0, None, |_| unreachable!())
                .unwrap();
        }
        assert!(exec.completed_claims.len() <= MAX_HISTORY);
        assert!(exec.completed_commands.len() <= MAX_HISTORY);

        for i in 0..(MAX_HISTORY + 20) {
            let cid = format!("cmd-cancel-cap-{i}");
            exec.cancel_from_sender_at(&cid, t0);
        }
        assert!(exec.cancelled_commands.len() <= MAX_HISTORY);
    }

    #[test]
    fn stage_with_lease_clamps_shortens_only_and_pending_card_expires_without_execution() {
        let mut exec = RemoteExecutor::default();
        let t0 = Instant::now();
        let payload = json!({ "kind": "share_link", "url": "https://example.com/path" });

        // Lease > 120s clamps down to LEASE_SECONDS (120s)
        let card_max = exec
            .stage_claimed_command_with_lease("cmd-max", "claim-max", "Admin", &payload, 999, t0)
            .unwrap();
        assert_eq!(card_max.lease_expires_at, t0 + Duration::from_secs(LEASE_SECONDS));

        // Lease < 120s shortens to server remaining seconds; 0 clamps to 1s
        let card_short = exec
            .stage_claimed_command_with_lease("cmd-short", "claim-short", "Admin", &payload, 30, t0)
            .unwrap();
        assert_eq!(card_short.lease_expires_at, t0 + Duration::from_secs(30));

        // Re-staging the same claim at t0+10 with lease=120 NEVER extends past t0+30
        let card_restaged = exec
            .stage_claimed_command_with_lease(
                "cmd-short",
                "claim-short",
                "Admin",
                &payload,
                120,
                t0 + Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(card_restaged.lease_expires_at, t0 + Duration::from_secs(30));

        // `pending_card` returns Some before expiry and None at/after expiry
        assert!(exec.pending_card("cmd-short", t0 + Duration::from_secs(29)).is_some());
        assert!(exec.pending_card("cmd-short", t0 + Duration::from_secs(30)).is_none());

        let card_min = exec
            .stage_claimed_command_with_lease("cmd-min", "claim-min", "Admin", &payload, 0, t0)
            .unwrap();
        assert_eq!(card_min.lease_expires_at, t0 + Duration::from_secs(1));
    }
}
