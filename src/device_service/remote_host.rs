//! Profile-isolated local host bridge for the approval-gated `RemoteExecutor`.
//!
//! Mediates `POST /v1/remote-executor` requests from `RestrictedPage::RemoteTasks`,
//! enforcing fail-closed Authenticode verification before any state or cache lookup,
//! one-time `approval_nonce` consumption, server-fixed `CARGO_PKG_VERSION`, and
//! cross-profile blocking for `open_url`.

use super::remote_executor::{
    rejected_payload, RemoteApprovalCard, RemoteCommandPayload, RemoteExecutor,
    RemoteExecutorError, LEASE_SECONDS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Maximum JSON request body size accepted by the local remote-executor endpoint.
pub const MAX_EXECUTOR_REQUEST_BYTES: usize = 32 * 1024;

const MAX_PAYLOAD_DEPTH: usize = 32;
const MAX_NONCE_LEN: usize = 128;

const INVALID_REQUEST: &str = "원격 명령 실행기 요청 형식이 올바르지 않습니다.";
const INTEGRITY_FAILED: &str = "원격 명령 실행기의 서명 무결성을 확인하지 못했습니다.";
const STATE_CHANGED: &str = "수신된 작업 상태가 바뀌었습니다. 작업을 다시 확인하세요.";
const PROFILE_MISMATCH: &str =
    "다른 프로필 대상 작업입니다. 대상 프로필에서 확인하거나 거절하세요.";

const CAPABILITIES: [&str; 4] = ["device_info", "count_text", "share_link", "open_url"];

struct PendingNonce {
    claim_id: String,
    nonce: String,
    expires_at: Instant,
}

struct ProfileExecutorState {
    executor: RemoteExecutor,
    pending_nonces: HashMap<String, PendingNonce>,
}

impl ProfileExecutorState {
    fn new() -> Self {
        Self {
            executor: RemoteExecutor::default(),
            pending_nonces: HashMap::new(),
        }
    }

    fn prune_nonces(&mut self, now: Instant) {
        let executor = &mut self.executor;
        self.pending_nonces.retain(|command_id, entry| {
            now < entry.expires_at
                && executor
                    .pending_card(command_id, now)
                    .is_some_and(|card| card.claim_id == entry.claim_id)
        });
    }
}

static PROFILE_EXECUTORS: Mutex<BTreeMap<PathBuf, Arc<Mutex<ProfileExecutorState>>>> =
    Mutex::new(BTreeMap::new());
static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ExecutorRequest {
    Stage {
        #[serde(rename = "type")]
        kind: String,
        command_id: String,
        claim_id: String,
        sender_device_label: String,
        payload: Value,
        #[serde(default)]
        lease_remaining_secs: Option<u64>,
    },
    Cancel {
        #[serde(rename = "type")]
        kind: String,
        command_id: String,
    },
    Resolve {
        #[serde(rename = "type")]
        kind: String,
        command_id: String,
        claim_id: String,
        approval_nonce: String,
        allow: bool,
    },
    Status {
        #[serde(rename = "type")]
        kind: String,
        command_id: String,
    },
}

impl ExecutorRequest {
    fn kind(&self) -> &str {
        match self {
            Self::Stage { kind, .. }
            | Self::Cancel { kind, .. }
            | Self::Resolve { kind, .. }
            | Self::Status { kind, .. } => kind,
        }
    }
}

fn profile_lock_key(profile_dir: &Path) -> PathBuf {
    let abs = fs::canonicalize(profile_dir)
        .or_else(|_| std::path::absolute(profile_dir))
        .unwrap_or_else(|_| profile_dir.to_path_buf());
    #[cfg(windows)]
    {
        let mut raw = abs.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{stripped}");
        } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            raw = stripped.to_owned();
        }
        while raw.len() > 3 && raw.ends_with('\\') {
            raw.pop();
        }
        PathBuf::from(raw.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        abs
    }
}

/// Derives the active profile identifier directly from the trusted host `profile_dir`
/// using the `profile_family` directory layout (`<stem>.profiles/<id>` vs default profile).
fn derive_active_profile_id(profile_dir: &Path) -> Option<String> {
    let name = profile_dir.file_name()?.to_str()?;
    let parent_is_family = profile_dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".profiles") && n.len() > ".profiles".len());
    if parent_is_family && super::valid_id(name) {
        Some(name.to_owned())
    } else {
        Some(crate::profile_family::DEFAULT_ID.to_owned())
    }
}

fn executor_for(profile_dir: &Path) -> Arc<Mutex<ProfileExecutorState>> {
    let key = profile_lock_key(profile_dir);
    let mut map = PROFILE_EXECUTORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        map.entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(ProfileExecutorState::new()))),
    )
}

fn next_approval_nonce() -> String {
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{seq:x}-{}", uuid::Uuid::new_v4().simple())
}

fn valid_nonce(nonce: &str) -> bool {
    (1..=MAX_NONCE_LEN).contains(&nonce.len())
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    unsafe { std::ptr::read_volatile(&diff) == 0 }
}

fn within_depth(value: &Value, remaining: usize) -> bool {
    remaining != 0
        && match value {
            Value::Array(items) => items.iter().all(|item| within_depth(item, remaining - 1)),
            Value::Object(items) => items.values().all(|item| within_depth(item, remaining - 1)),
            _ => true,
        }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn serialize_card(
    card: &RemoteApprovalCard,
    now: Instant,
    now_unix_ms: u64,
    active_profile_id: Option<&str>,
    approval_nonce: Option<&str>,
) -> Value {
    let remaining_secs = card.lease_expires_at.saturating_duration_since(now).as_secs();
    let lease_expires_at_ms = now_unix_ms.saturating_add(remaining_secs.saturating_mul(1_000));
    let profile_mismatch = card
        .target_profile_id
        .as_deref()
        .is_some_and(|target| active_profile_id != Some(target));
    let mut obj = json!({
        "command_id": card.command_id,
        "claim_id": card.claim_id,
        "sender_device_label": card.sender_device_label,
        "target_profile_id": card.target_profile_id,
        "active_profile_id": active_profile_id,
        "profile_mismatch": profile_mismatch,
        "kind": card.kind,
        "full_text_or_url": card.full_text_or_url,
        "lease_remaining_secs": remaining_secs,
        "lease_expires_at_ms": lease_expires_at_ms,
    });
    if let (Some(nonce), Some(map)) = (approval_nonce, obj.as_object_mut()) {
        map.insert("approval_nonce".to_owned(), Value::String(nonce.to_owned()));
    }
    obj
}

/// Public entry point called by the CEF host for `POST /v1/remote-executor`.
pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    #[cfg(all(windows, not(debug_assertions), not(test)))]
    let exe = std::env::current_exe().map_err(|_| INTEGRITY_FAILED.to_owned())?;
    #[cfg(all(windows, not(debug_assertions), not(test)))]
    let helper_binary = Some((
        exe.as_path(),
        crate::integrity::SignaturePolicy::release(None),
    ));
    #[cfg(any(not(windows), debug_assertions, test))]
    let helper_binary = None;

    handle_request_at(
        profile_dir,
        body,
        Instant::now(),
        unix_now_ms(),
        helper_binary,
    )
}

/// Deterministic, testable entry point with explicit monotonic clock, wall-clock ms,
/// and optional Authenticode binary policy.
pub fn handle_request_at(
    profile_dir: &Path,
    body: &[u8],
    now: Instant,
    now_unix_ms: u64,
    helper_binary: Option<(&Path, crate::integrity::SignaturePolicy<'_>)>,
) -> Result<Value, String> {
    if body.len() > MAX_EXECUTOR_REQUEST_BYTES {
        return Err(INVALID_REQUEST.to_owned());
    }
    let request: ExecutorRequest =
        serde_json::from_slice(body).map_err(|_| INVALID_REQUEST.to_owned())?;
    if request.kind() != "naru_remote_executor" {
        return Err(INVALID_REQUEST.to_owned());
    }

    let active_profile_id = derive_active_profile_id(profile_dir);

    match request {
        ExecutorRequest::Stage {
            command_id,
            claim_id,
            sender_device_label,
            payload,
            lease_remaining_secs,
            ..
        } => {
            // Fail-closed: verify helper binary Authenticode integrity FIRST before any
            // state lookup, idempotent cache return, or payload staging.
            let binary_probe = json!({ "kind": "device_info" });
            super::verify_remote_execution_hook(&binary_probe, helper_binary)?;

            if !within_depth(&payload, MAX_PAYLOAD_DEPTH) {
                return Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "unsupported",
                    "reason": "malformed_payload",
                    "server_report": rejected_payload("unsupported"),
                }));
            }

            // Validate payload semantics (`helper_binary` was already authenticated fail-closed above).
            let hook_result = super::verify_remote_execution_hook(&payload, None);
            if let Err(ref msg) = hook_result {
                if msg == INTEGRITY_FAILED {
                    return Err(INTEGRITY_FAILED.to_owned());
                }
            }

            let lease_secs = lease_remaining_secs.unwrap_or(LEASE_SECONDS);
            let state_arc = executor_for(profile_dir);
            let mut state = state_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            match state.executor.stage_claimed_command_with_lease(
                &command_id,
                &claim_id,
                &sender_device_label,
                &payload,
                lease_secs,
                now,
            ) {
                Ok(card) => {
                    // Defense-in-depth: never stage a payload that failed `verify_remote_execution_hook`.
                    if hook_result.is_err() {
                        state.executor.cancel_from_sender_at(&command_id, now);
                        state.pending_nonces.remove(&command_id);
                        return Ok(json!({
                            "ok": true,
                            "staged": false,
                            "code": "unsupported",
                            "reason": "unsupported",
                            "server_report": rejected_payload("unsupported"),
                        }));
                    }
                    state.prune_nonces(now);
                    let nonce = match state.pending_nonces.get_mut(&command_id) {
                        Some(existing)
                            if existing.claim_id == card.claim_id && now < existing.expires_at =>
                        {
                            existing.expires_at = card.lease_expires_at;
                            existing.nonce.clone()
                        }
                        _ => {
                            let minted = next_approval_nonce();
                            state.pending_nonces.insert(
                                command_id.clone(),
                                PendingNonce {
                                    claim_id: card.claim_id.clone(),
                                    nonce: minted.clone(),
                                    expires_at: card.lease_expires_at,
                                },
                            );
                            minted
                        }
                    };
                    Ok(json!({
                        "ok": true,
                        "staged": true,
                        "card": serialize_card(
                            &card,
                            now,
                            now_unix_ms,
                            active_profile_id.as_deref(),
                            Some(&nonce),
                        ),
                    }))
                }
                Err((RemoteExecutorError::CancelledBySender, _)) => {
                    state.pending_nonces.remove(&command_id);
                    Ok(json!({
                        "ok": true,
                        "staged": false,
                        "code": "cancelled_by_sender",
                        "server_report": Value::Null,
                    }))
                }
                Err((
                    RemoteExecutorError::UnsupportedPayload("duplicate_completed_claim"),
                    cached,
                )) => {
                    state.pending_nonces.remove(&command_id);
                    Ok(json!({
                        "ok": true,
                        "staged": false,
                        "code": "duplicate_completed_claim",
                        "cached_result": cached,
                    }))
                }
                Err((RemoteExecutorError::UnsupportedPayload("active_queue_full"), _)) => Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "busy",
                    "server_report": Value::Null,
                })),
                Err((RemoteExecutorError::UnsupportedPayload(reason), report)) => Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "unsupported",
                    "reason": reason,
                    "server_report": report,
                })),
                Err((RemoteExecutorError::InvalidSenderLabel, report)) => Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "unsupported",
                    "reason": "invalid_sender_label",
                    "server_report": report,
                })),
                Err((RemoteExecutorError::InvalidIdentifier, report)) => Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "unsupported",
                    "reason": "invalid_identifier",
                    "server_report": report,
                })),
                Err((RemoteExecutorError::IntegrityCheckFailed(_), _)) => {
                    Err(INTEGRITY_FAILED.to_owned())
                }
                Err((RemoteExecutorError::UnknownCommand, report)) => Ok(json!({
                    "ok": true,
                    "staged": false,
                    "code": "unsupported",
                    "reason": "unknown_command",
                    "server_report": report,
                })),
            }
        }
        ExecutorRequest::Cancel { command_id, .. } => {
            if !super::valid_id(&command_id) {
                return Err(INVALID_REQUEST.to_owned());
            }
            let state_arc = executor_for(profile_dir);
            let mut state = state_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let was_active = state.executor.cancel_from_sender_at(&command_id, now);
            state.pending_nonces.remove(&command_id);
            Ok(json!({
                "ok": true,
                "command_id": command_id,
                "was_active": was_active,
            }))
        }
        ExecutorRequest::Resolve {
            command_id,
            claim_id,
            approval_nonce,
            allow,
            ..
        } => {
            // Fail-closed: verify helper binary Authenticode integrity FIRST before any
            // state lookup, nonce check, or idempotent cache return.
            let binary_probe = json!({ "kind": "device_info" });
            super::verify_remote_execution_hook(&binary_probe, helper_binary)?;

            if !super::valid_id(&command_id)
                || !super::valid_id(&claim_id)
                || !valid_nonce(&approval_nonce)
            {
                return Err(STATE_CHANGED.to_owned());
            }

            let state_arc = executor_for(profile_dir);
            let mut state = state_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            if state.executor.is_cancelled(&command_id, now) {
                state.pending_nonces.remove(&command_id);
                return Ok(json!({
                    "ok": true,
                    "code": "cancelled_by_sender",
                    "result": Value::Null,
                }));
            }

            let nonce_valid = state.pending_nonces.get(&command_id).is_some_and(|entry| {
                entry.claim_id == claim_id
                    && constant_time_eq(entry.nonce.as_bytes(), approval_nonce.as_bytes())
            });
            if !nonce_valid {
                return Err(STATE_CHANGED.to_owned());
            }

            let pending = state.executor.pending_card(&command_id, now);
            let card_target_profile = pending.as_ref().and_then(|c| c.target_profile_id.clone());

            // Fail-closed cross-profile check for `open_url`: block approval when `target_profile_id`
            // is specified and does not match the current active profile (including when unknown).
            if allow {
                if let Some(card) = pending.as_ref() {
                    if card.kind == "open_url"
                        && card
                            .target_profile_id
                            .as_deref()
                            .is_some_and(|target| active_profile_id.as_deref() != Some(target))
                    {
                        return Err(PROFILE_MISMATCH.to_owned());
                    }
                }
            }

            let mut reviewed_link: Option<String> = None;
            let mut resolved_target_profile: Option<String> = None;
            let active_for_runner = active_profile_id.as_deref();

            let outcome = state.executor.resolve_approval(
                &command_id,
                &claim_id,
                allow,
                now,
                helper_binary,
                |payload| match payload {
                    RemoteCommandPayload::DeviceInfo {} => json!({
                        "outcome": "completed",
                        "kind": "device_info",
                        "version": env!("CARGO_PKG_VERSION"),
                        "capabilities": CAPABILITIES,
                    }),
                    RemoteCommandPayload::CountText { text } => json!({
                        "outcome": "completed",
                        "kind": "count_text",
                        "count": text.chars().count() as u64,
                    }),
                    RemoteCommandPayload::ShareLink { url } => {
                        reviewed_link = Some(url.clone());
                        json!({
                            "outcome": "completed",
                            "kind": "share_link",
                        })
                    }
                    RemoteCommandPayload::OpenUrl { url, profile_id } => {
                        if profile_id
                            .as_deref()
                            .is_some_and(|target| active_for_runner != Some(target))
                        {
                            return rejected_payload("unsupported");
                        }
                        reviewed_link = Some(url.clone());
                        resolved_target_profile = profile_id.clone();
                        json!({
                            "outcome": "completed",
                            "kind": "open_url",
                        })
                    }
                    RemoteCommandPayload::RunPrompt { .. } => rejected_payload("unsupported"),
                },
            );

            match outcome {
                Ok(result) => {
                    // Consume the one-time approval nonce on terminal resolution.
                    state.pending_nonces.remove(&command_id);
                    let completed_link = if allow && result["outcome"].as_str() == Some("completed")
                    {
                        reviewed_link
                    } else {
                        None
                    };
                    Ok(json!({
                        "ok": true,
                        "code": "resolved",
                        "result": result,
                        "reviewed_link": completed_link,
                        "target_profile_id": resolved_target_profile.or(card_target_profile),
                        "active_profile_id": active_profile_id,
                    }))
                }
                Err(RemoteExecutorError::CancelledBySender) => {
                    state.pending_nonces.remove(&command_id);
                    Ok(json!({
                        "ok": true,
                        "code": "cancelled_by_sender",
                        "result": Value::Null,
                    }))
                }
                Err(RemoteExecutorError::IntegrityCheckFailed(_)) => {
                    Err(INTEGRITY_FAILED.to_owned())
                }
                Err(
                    RemoteExecutorError::UnknownCommand
                    | RemoteExecutorError::InvalidIdentifier
                    | RemoteExecutorError::InvalidSenderLabel
                    | RemoteExecutorError::UnsupportedPayload(_),
                ) => Err(STATE_CHANGED.to_owned()),
            }
        }
        ExecutorRequest::Status { command_id, .. } => {
            if !super::valid_id(&command_id) {
                return Err(INVALID_REQUEST.to_owned());
            }
            let state_arc = executor_for(profile_dir);
            let mut state = state_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let card = state.executor.pending_card(&command_id, now).map(|c| {
                serialize_card(&c, now, now_unix_ms, active_profile_id.as_deref(), None)
            });
            let active_count = state.executor.active_claim_count();
            Ok(json!({
                "ok": true,
                "active_count": active_count,
                "card": card,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn unique_profile_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "naru-remote-host-test-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn named_profile_dir(profile_id: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("naru-family-{}.profiles", uuid::Uuid::new_v4().simple()))
            .join(profile_id)
    }

    fn call(
        profile: &Path,
        req: Value,
        now: Instant,
        now_ms: u64,
        helper: Option<(&Path, crate::integrity::SignaturePolicy<'_>)>,
    ) -> Result<Value, String> {
        let bytes = serde_json::to_vec(&req).unwrap();
        handle_request_at(profile, &bytes, now, now_ms, helper)
    }

    #[test]
    fn stage_returns_card_without_execution_clamps_lease_and_resolves_once_with_nonce() {
        let profile = unique_profile_dir("stage-resolve");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;

        let staged = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "sender_device_label": "계정 관리자",
                "payload": { "kind": "device_info" },
                "lease_remaining_secs": 300
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();

        assert_eq!(staged["ok"], true);
        assert_eq!(staged["staged"], true);
        assert_eq!(staged["card"]["command_id"], "cmd-1");
        assert_eq!(staged["card"]["claim_id"], "claim-1");
        assert_eq!(staged["card"]["sender_device_label"], "계정 관리자");
        assert_eq!(staged["card"]["kind"], "device_info");
        assert_eq!(staged["card"]["lease_remaining_secs"], LEASE_SECONDS);
        assert_eq!(
            staged["card"]["lease_expires_at_ms"],
            t0_ms + LEASE_SECONDS * 1_000
        );
        let nonce = staged["card"]["approval_nonce"].as_str().unwrap().to_owned();
        assert!(!nonce.is_empty());

        // `status` shows active pending card without leaking `approval_nonce`.
        let status = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "status",
                "command_id": "cmd-1"
            }),
            t0 + Duration::from_secs(5),
            t0_ms + 5_000,
            None,
        )
        .unwrap();
        assert_eq!(status["active_count"], 1);
        assert_eq!(status["card"]["command_id"], "cmd-1");
        assert!(status["card"].get("approval_nonce").is_none());

        // External `app_version` field is rejected by `deny_unknown_fields`.
        assert!(call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "approval_nonce": nonce,
                "allow": true,
                "app_version": "9.9.9-spoofed"
            }),
            t0 + Duration::from_secs(10),
            t0_ms + 10_000,
            None,
        )
        .is_err());

        // Wrong nonce is rejected fail-closed.
        assert!(call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "approval_nonce": "wrong-nonce",
                "allow": true
            }),
            t0 + Duration::from_secs(10),
            t0_ms + 10_000,
            None,
        )
        .is_err());

        // Valid nonce executes once with fixed `CARGO_PKG_VERSION` and 4 capabilities.
        let resolved = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "approval_nonce": nonce,
                "allow": true
            }),
            t0 + Duration::from_secs(10),
            t0_ms + 10_000,
            None,
        )
        .unwrap();
        assert_eq!(resolved["ok"], true);
        assert_eq!(resolved["code"], "resolved");
        assert_eq!(
            resolved["result"],
            json!({
                "outcome": "completed",
                "kind": "device_info",
                "version": env!("CARGO_PKG_VERSION"),
                "capabilities": ["device_info", "count_text", "share_link", "open_url"]
            })
        );

        // Replaying `resolve` with the consumed one-time nonce is rejected.
        assert!(call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "approval_nonce": nonce,
                "allow": true
            }),
            t0 + Duration::from_secs(11),
            t0_ms + 11_000,
            None,
        )
        .is_err());

        // Re-staging the completed claim returns the idempotent cached result.
        let dup = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-1",
                "claim_id": "claim-1",
                "sender_device_label": "계정 관리자",
                "payload": { "kind": "device_info" },
                "lease_remaining_secs": 100
            }),
            t0 + Duration::from_secs(12),
            t0_ms + 12_000,
            None,
        )
        .unwrap();
        assert_eq!(dup["staged"], false);
        assert_eq!(dup["code"], "duplicate_completed_claim");
        assert_eq!(dup["cached_result"], resolved["result"]);
    }

    #[test]
    fn expiry_and_denial_have_zero_side_effects_and_no_reviewed_link() {
        let profile = unique_profile_dir("expiry-deny");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;

        // 1. Explicit denial (`allow: false`)
        let s1 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-deny",
                "claim_id": "claim-deny",
                "sender_device_label": "Admin",
                "payload": { "kind": "share_link", "url": "https://example.com/denied" },
                "lease_remaining_secs": 60
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        let n1 = s1["card"]["approval_nonce"].as_str().unwrap();
        let r1 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-deny",
                "claim_id": "claim-deny",
                "approval_nonce": n1,
                "allow": false
            }),
            t0 + Duration::from_secs(5),
            t0_ms + 5_000,
            None,
        )
        .unwrap();
        assert_eq!(r1["result"], json!({ "outcome": "rejected", "reason": "user" }));
        assert!(r1["reviewed_link"].is_null());

        // 2. Lease expiry -> `allow: true` still rejects with `reason: "user"` and null link
        let s2 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-exp",
                "claim_id": "claim-exp",
                "sender_device_label": "Admin",
                "payload": { "kind": "share_link", "url": "https://example.com/expired" },
                "lease_remaining_secs": 30
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        let n2 = s2["card"]["approval_nonce"].as_str().unwrap();
        let r2 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-exp",
                "claim_id": "claim-exp",
                "approval_nonce": n2,
                "allow": true
            }),
            t0 + Duration::from_secs(30),
            t0_ms + 30_000,
            None,
        )
        .unwrap();
        assert_eq!(r2["result"], json!({ "outcome": "rejected", "reason": "user" }));
        assert!(r2["reviewed_link"].is_null());
    }

    #[test]
    fn cancel_before_and_after_stage_blocks_restaging_and_resolution() {
        let profile = unique_profile_dir("cancel");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;

        // Pre-stage cancel
        let c1 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "cancel",
                "command_id": "cmd-pre"
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(c1["was_active"], false);

        let s1 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-pre",
                "claim_id": "claim-pre",
                "sender_device_label": "Admin",
                "payload": { "kind": "count_text", "text": "hello" }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(s1["staged"], false);
        assert_eq!(s1["code"], "cancelled_by_sender");
        assert!(s1["server_report"].is_null());

        // Post-stage cancel
        let s2 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-post",
                "claim_id": "claim-post",
                "sender_device_label": "Admin",
                "payload": { "kind": "count_text", "text": "hello" }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        let n2 = s2["card"]["approval_nonce"].as_str().unwrap();

        let c2 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "cancel",
                "command_id": "cmd-post"
            }),
            t0 + Duration::from_secs(1),
            t0_ms + 1_000,
            None,
        )
        .unwrap();
        assert_eq!(c2["was_active"], true);

        let r2 = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-post",
                "claim_id": "claim-post",
                "approval_nonce": n2,
                "allow": true
            }),
            t0 + Duration::from_secs(2),
            t0_ms + 2_000,
            None,
        )
        .unwrap();
        assert_eq!(r2["code"], "cancelled_by_sender");
        assert!(r2["result"].is_null());
    }

    #[test]
    fn blocks_full_access_bidi_bad_url_and_mismatched_open_url_profile() {
        let default_profile = unique_profile_dir("security-default");
        let work_profile = named_profile_dir("work_profile");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;

        // 1. `full-access` rejected immediately at stage without polluting cache
        let esc = call(
            &default_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-esc",
                "claim_id": "claim-esc",
                "sender_device_label": "Admin",
                "payload": {
                    "kind": "run_prompt",
                    "prompt": "do things",
                    "permission_mode": "full-access"
                }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(esc["staged"], false);
        assert_eq!(esc["code"], "unsupported");
        assert_eq!(esc["reason"], "forbidden_permission_mode");
        assert_eq!(
            esc["server_report"],
            json!({ "outcome": "rejected", "reason": "unsupported" })
        );

        // 2. BiDi U+202E in sender label and unsupported scheme URLs blocked
        for (cid, sender, payload) in [
            (
                "cmd-bidi",
                "Trusted\u{202E}Admin",
                json!({ "kind": "device_info" }),
            ),
            (
                "cmd-js",
                "Admin",
                json!({ "kind": "share_link", "url": "javascript:alert(1)" }),
            ),
            (
                "cmd-file",
                "Admin",
                json!({ "kind": "open_url", "url": "file:///C:/Windows/win.ini" }),
            ),
        ] {
            let reply = call(
                &default_profile,
                json!({
                    "type": "naru_remote_executor",
                    "action": "stage",
                    "command_id": cid,
                    "claim_id": format!("claim-{cid}"),
                    "sender_device_label": sender,
                    "payload": payload
                }),
                t0,
                t0_ms,
                None,
            )
            .unwrap();
            assert_eq!(reply["staged"], false, "{cid}");
            assert_eq!(reply["code"], "unsupported", "{cid}");
        }

        // 3. `open_url` targeting `work_profile` on `default` profile fails closed on approval,
        //    while recipient can still reject, and succeeds on matching `work_profile`.
        let mismatch_stage = call(
            &default_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-open-mismatch",
                "claim_id": "claim-open-mismatch",
                "sender_device_label": "Admin",
                "payload": {
                    "kind": "open_url",
                    "url": "https://docs.example.com/work",
                    "profile_id": "work_profile"
                }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(mismatch_stage["staged"], true);
        assert_eq!(mismatch_stage["card"]["profile_mismatch"], true);
        assert_eq!(mismatch_stage["card"]["target_profile_id"], "work_profile");
        assert_eq!(mismatch_stage["card"]["active_profile_id"], "default");
        let mismatch_nonce = mismatch_stage["card"]["approval_nonce"].as_str().unwrap();

        // Approving on mismatched profile fails closed!
        assert!(call(
            &default_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-open-mismatch",
                "claim_id": "claim-open-mismatch",
                "approval_nonce": mismatch_nonce,
                "allow": true
            }),
            t0 + Duration::from_secs(1),
            t0_ms + 1_000,
            None,
        )
        .is_err());

        // Rejecting on mismatched profile still works cleanly.
        let denied = call(
            &default_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-open-mismatch",
                "claim_id": "claim-open-mismatch",
                "approval_nonce": mismatch_nonce,
                "allow": false
            }),
            t0 + Duration::from_secs(2),
            t0_ms + 2_000,
            None,
        )
        .unwrap();
        assert_eq!(denied["result"], json!({ "outcome": "rejected", "reason": "user" }));
        assert!(denied["reviewed_link"].is_null());

        // Matching `work_profile` approves cleanly and returns `reviewed_link`.
        let match_stage = call(
            &work_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-open-match",
                "claim_id": "claim-open-match",
                "sender_device_label": "Admin",
                "payload": {
                    "kind": "open_url",
                    "url": "https://docs.example.com/work",
                    "profile_id": "work_profile"
                }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(match_stage["card"]["profile_mismatch"], false);
        assert_eq!(match_stage["card"]["active_profile_id"], "work_profile");
        let match_nonce = match_stage["card"]["approval_nonce"].as_str().unwrap();
        let ok = call(
            &work_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-open-match",
                "claim_id": "claim-open-match",
                "approval_nonce": match_nonce,
                "allow": true
            }),
            t0 + Duration::from_secs(1),
            t0_ms + 1_000,
            None,
        )
        .unwrap();
        assert_eq!(ok["result"], json!({ "outcome": "completed", "kind": "open_url" }));
        assert_eq!(ok["reviewed_link"], "https://docs.example.com/work");
        assert_eq!(ok["target_profile_id"], "work_profile");
    }

    #[cfg(windows)]
    #[test]
    fn unsigned_release_policy_fails_closed_before_state_or_cache_lookup() {
        let profile = unique_profile_dir("authenticode");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;
        let unsigned_exe = std::env::current_exe().unwrap();
        let release_policy = Some((
            unsigned_exe.as_path(),
            crate::integrity::SignaturePolicy::release(None),
        ));

        // 1. Complete a command under dev/None policy so it enters the idempotency cache.
        let staged = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-cached",
                "claim_id": "claim-cached",
                "sender_device_label": "Admin",
                "payload": { "kind": "count_text", "text": "abc" }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        let nonce = staged["card"]["approval_nonce"].as_str().unwrap();
        let done = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-cached",
                "claim_id": "claim-cached",
                "approval_nonce": nonce,
                "allow": true
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(done["result"]["count"], 3);

        // 2. Even for an already-completed claim in the cache, `stage` with release policy MUST fail closed!
        let stage_err = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-cached",
                "claim_id": "claim-cached",
                "sender_device_label": "Admin",
                "payload": { "kind": "count_text", "text": "abc" }
            }),
            t0,
            t0_ms,
            release_policy,
        )
        .unwrap_err();
        assert_eq!(stage_err, INTEGRITY_FAILED);

        // 3. `resolve` with release policy MUST fail closed BEFORE cache/nonce/state lookup!
        let resolve_err = call(
            &profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-cached",
                "claim_id": "claim-cached",
                "approval_nonce": nonce,
                "allow": true
            }),
            t0,
            t0_ms,
            release_policy,
        )
        .unwrap_err();
        assert_eq!(resolve_err, INTEGRITY_FAILED);
    }

    #[test]
    fn open_url_fails_closed_when_active_profile_is_unknown() {
        let root_like_profile = Path::new("/");
        let t0 = Instant::now();
        let t0_ms = 1_795_340_000_000u64;

        let staged = call(
            root_like_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "stage",
                "command_id": "cmd-unknown-profile",
                "claim_id": "claim-unknown-profile",
                "sender_device_label": "Phone",
                "payload": {
                    "kind": "open_url",
                    "url": "https://example.test/private",
                    "profile_id": "work_profile"
                }
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap();
        assert_eq!(staged["card"]["active_profile_id"], Value::Null);
        assert_eq!(staged["card"]["profile_mismatch"], true);

        let nonce = staged["card"]["approval_nonce"].as_str().unwrap();
        let err = call(
            root_like_profile,
            json!({
                "type": "naru_remote_executor",
                "action": "resolve",
                "command_id": "cmd-unknown-profile",
                "claim_id": "claim-unknown-profile",
                "approval_nonce": nonce,
                "allow": true
            }),
            t0,
            t0_ms,
            None,
        )
        .unwrap_err();
        assert_eq!(err, PROFILE_MISMATCH);
    }
}
