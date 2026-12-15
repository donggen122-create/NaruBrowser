//! Live Routine Webhook Trigger Bridge & Verified 2-Phase Outbound Delivery Engine
//! (NaruBrowser v1.2.0, Track 2).
//!
//! Mounted from `src/channels.rs` as `pub mod delivery;`.
//!
//! Security invariants:
//! - Webhook triggers are strictly deduplicated (`seen_deliveries` persisted to `channels.json`),
//!   isolated via `wrap_untrusted_webhook_payload`, and clamped to a non-escalatable
//!   `WebhookExecutionCeiling` (`read_only`, `allow_shell: false`, `allow_auto_approve: false`,
//!   `closed_gate: true`).
//! - Outbound reply delivery enforces a Claim-Before-Send 2-phase state machine:
//!   - Phase 1 (under `profile_channel_lock`): validates approval, channel enabled state,
//!     immutable `(approved_url_snapshot, approved_text_sha256)`, `in_flight_since_unix.is_none()`,
//!     and `attempt_count < MAX_DELIVERY_ATTEMPTS`; persists `in_flight_since_unix` to disk
//!     BEFORE network I/O so crashes never cause automatic double-send replay.
//!   - Phase 2 (network I/O without holding lock): resolves DNS via
//!     `resolve_and_verify_public_https_url` and pins the verified `SocketAddr` list into a
//!     per-request `reqwest::blocking::Client` (`resolve_to_addrs`, `redirect::Policy::none()`,
//!     `no_proxy()`, `min_tls_version(TLS_1_2)`, 5s connect / 10s total timeout, 32 KiB
//!     streaming response cap).
//!   - Phase 3 (under `profile_channel_lock`): marks `dispatched_at_unix` on success or clears
//!     `in_flight_since_unix` and records `scrub_channel_error`-redacted error on failure.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

use reqwest::{
    blocking::Client, header::CONTENT_TYPE, redirect::Policy, tls::Version as TlsVersion,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::{Host, Url};

use crate::device_service::channels_client::scrub_channel_error;

use super::{
    current_unix_secs, load_channels_state, profile_channel_lock, record_seen_delivery,
    resolve_and_verify_public_https_url, save_channels_state, sha256_hex, valid_id,
    validate_public_https_url, wrap_untrusted_webhook_payload, LocalChannelConfig,
    LocalChannelKind, PendingOutboundReply, ZeroizingBytes,
};

pub const MAX_DELIVERY_ATTEMPTS: u32 = 3;
pub const MAX_OUTBOUND_RESPONSE_BYTES: usize = 32 * 1024;
pub const MAX_SLACK_TEXT_CHARS: usize = 4000;
pub const MAX_DISCORD_CONTENT_CHARS: usize = 2000;
pub const MAX_TELEGRAM_TEXT_CHARS: usize = 4096;
const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const OUTBOUND_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Webhook event polled from `GET /v1/accounts/{id}/webhooks/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerWebhookEvent {
    pub id: String,
    pub sequence: u64,
    pub hook_id: String,
    pub routine_id: String,
    pub delivery_id: String,
    pub received_at: u64,
    pub payload_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<u64>,
}

/// Hardcoded, non-escalatable execution ceiling applied to every webhook-triggered routine.
/// Intentionally does not implement `Deserialize` so untrusted payloads cannot forge or widen it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WebhookExecutionCeiling {
    pub permission_mode_str: &'static str,
    pub allow_shell: bool,
    pub allow_auto_approve: bool,
    pub closed_gate: bool,
}

impl WebhookExecutionCeiling {
    pub const fn enforced() -> Self {
        Self {
            permission_mode_str: "read_only",
            allow_shell: false,
            allow_auto_approve: false,
            closed_gate: true,
        }
    }

    /// Rejects any caller/payload attempt to escalate above the webhook ceiling.
    pub fn validate_request(
        &self,
        requested_permission_mode: &str,
        requested_shell: bool,
        requested_auto_approve: bool,
        requested_open_gate: bool,
    ) -> Result<(), String> {
        if requested_permission_mode != self.permission_mode_str {
            return Err("웹훅 트리거는 read_only 권한 상한을 초과할 수 없습니다.".into());
        }
        if requested_shell && !self.allow_shell {
            return Err("웹훅 트리거에서는 쉘 명령 실행 권한을 요청할 수 없습니다.".into());
        }
        if requested_auto_approve && !self.allow_auto_approve {
            return Err("웹훅 트리거에서는 자동 승인 우회를 요청할 수 없습니다.".into());
        }
        if requested_open_gate && self.closed_gate {
            return Err("웹훅 트리거에서는 승인 게이트 해제를 요청할 수 없습니다.".into());
        }
        Ok(())
    }
}

/// Actionable, isolated routine trigger derived from an unacked `ServerWebhookEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebhookTriggerPlan {
    pub event_id: String,
    pub hook_id: String,
    pub routine_id: String,
    pub delivery_id: String,
    pub received_at: u64,
    pub wrapped_payload: String,
    pub ceiling: WebhookExecutionCeiling,
}

/// Matches unacked server webhook events against enabled local bindings, deduplicates
/// idempotently via `record_seen_delivery` (persisting `channels.json`), wraps untrusted
/// payloads, and attaches the hardcoded non-escalatable `WebhookExecutionCeiling`.
pub fn plan_webhook_triggers(
    profile_dir: &Path,
    events: &[ServerWebhookEvent],
) -> Result<Vec<WebhookTriggerPlan>, String> {
    let profile_mutex = profile_channel_lock(profile_dir);
    let _guard = profile_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = load_channels_state(profile_dir)?;

    let mut plans = Vec::new();
    let mut changed = false;

    for event in events {
        if event.acked_at.is_some() {
            continue;
        }
        if !valid_id(&event.id) || !valid_id(&event.hook_id) || !valid_id(&event.delivery_id) {
            return Err("유효하지 않은 웹훅 이벤트 식별자가 포함되어 있습니다.".into());
        }
        if !valid_id(&event.routine_id) {
            return Err("유효하지 않은 웹훅 루틴 식별자가 포함되어 있습니다.".into());
        }

        let Some(binding) = state
            .webhooks
            .iter()
            .find(|w| w.hook_id == event.hook_id && w.enabled)
            .cloned()
        else {
            continue;
        };

        // Prevent cross-routine spoofing: event routine must match the locally bound routine.
        if binding.routine_id != event.routine_id {
            continue;
        }

        if !record_seen_delivery(&mut state, &event.delivery_id)? {
            continue;
        }
        changed = true;

        let wrapped_payload =
            wrap_untrusted_webhook_payload(&binding.hook_id, &event.delivery_id, &event.payload_json);
        plans.push(WebhookTriggerPlan {
            event_id: event.id.clone(),
            hook_id: binding.hook_id,
            routine_id: binding.routine_id,
            delivery_id: event.delivery_id.clone(),
            received_at: event.received_at,
            wrapped_payload,
            ceiling: WebhookExecutionCeiling::enforced(),
        });
    }

    if changed {
        save_channels_state(profile_dir, &state)?;
    }
    Ok(plans)
}

/// Snapshot passed when outbound delivery routes through a pinned isolated plugin executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDeliveryContext {
    pub exe_path: String,
    pub sha256: String,
    pub channel_snapshot: LocalChannelConfig,
    pub reply_snapshot: PendingOutboundReply,
    pub vault_secret_name: Option<String>,
}

/// Verified outbound delivery payload passed to an `OutboundTransport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundDeliveryRequest {
    pub reply_id: String,
    pub channel_id: String,
    pub channel_kind: LocalChannelKind,
    pub outbound_url: String,
    pub recipient_id: String,
    pub text: String,
    pub text_sha256: String,
    pub plugin_delivery: Option<PluginDeliveryContext>,
}

/// Result returned by an `OutboundTransport` on HTTP 2xx delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundDeliveryReceipt {
    pub status_code: u16,
    pub response_bytes: usize,
}

/// Error returned by `OutboundTransport::send_classified`, distinguishing deterministic pre-dispatch
/// failures (safe to roll back `in_flight_since_unix` for retry) from uncertain post-dispatch
/// failures (keep `in_flight_since_unix` set to avoid duplicate delivery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundDeliveryError {
    pub message: String,
    pub post_dispatch_uncertain: bool,
}

impl OutboundDeliveryError {
    pub fn pre_dispatch(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            post_dispatch_uncertain: false,
        }
    }

    pub fn post_dispatch_uncertain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            post_dispatch_uncertain: true,
        }
    }
}

/// Vault checkout abstraction for checking out per-channel plugin tokens strictly into `ZeroizingBytes`.
pub trait ChannelVaultSecretResolver: Send + Sync {
    fn checkout_secret(&self, profile_dir: &Path, entry_name: &str)
        -> Result<ZeroizingBytes, String>;
}

/// Default production Vault resolver backed by `crate::shell_core::vault::checkout_channel_secret`.
#[derive(Debug, Default, Clone, Copy)]
pub struct VaultChannelSecretResolver;

impl VaultChannelSecretResolver {
    pub const fn new() -> Self {
        Self
    }
}

impl ChannelVaultSecretResolver for VaultChannelSecretResolver {
    fn checkout_secret(
        &self,
        profile_dir: &Path,
        entry_name: &str,
    ) -> Result<ZeroizingBytes, String> {
        #[cfg(windows)]
        {
            crate::shell_core::vault::checkout_channel_secret(
                profile_dir,
                entry_name,
                Instant::now(),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (profile_dir, entry_name);
            Err("Vault 채널 비밀 체크아웃은 Windows 환경에서만 지원됩니다.".into())
        }
    }
}

/// Combined outcome persisted by `deliver_approved_reply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub reply: PendingOutboundReply,
    pub status_code: u16,
    pub response_bytes: usize,
    pub pending_replies: Vec<PendingOutboundReply>,
}

/// Abstraction over outbound channel HTTPS delivery for deterministic testing.
pub trait OutboundTransport {
    fn send(&self, request: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String>;

    fn send_classified(
        &self,
        request: &OutboundDeliveryRequest,
    ) -> Result<OutboundDeliveryReceipt, OutboundDeliveryError> {
        self.send(request)
            .map_err(OutboundDeliveryError::pre_dispatch)
    }
}

/// Production DNS-pinned HTTPS transport (`resolve_to_addrs`, no redirects, no proxy,
/// TLS >= 1.2, strict 32 KiB streaming response cap), optionally bound to a profile Vault resolver
/// for `ScopedChannelToken` injection into isolated plugins.
#[derive(Clone, Default)]
pub struct PinnedHttpsTransport {
    profile_dir: Option<PathBuf>,
    vault_resolver: Option<Arc<dyn ChannelVaultSecretResolver>>,
}

impl PinnedHttpsTransport {
    pub const fn new() -> Self {
        Self {
            profile_dir: None,
            vault_resolver: None,
        }
    }

    pub fn with_vault_resolver(
        profile_dir: PathBuf,
        vault_resolver: Arc<dyn ChannelVaultSecretResolver>,
    ) -> Self {
        Self {
            profile_dir: Some(profile_dir),
            vault_resolver: Some(vault_resolver),
        }
    }
}

fn read_bounded_body<R: Read>(
    reader: R,
    content_length: Option<u64>,
    max_bytes: usize,
) -> Result<Vec<u8>, OutboundDeliveryError> {
    if content_length.is_some_and(|len| len > max_bytes as u64) {
        return Err(OutboundDeliveryError::post_dispatch_uncertain(format!(
            "외부 채널 응답 크기가 허용 상한({max_bytes}바이트)을 초과했습니다."
        )));
    }
    let mut buf = Vec::new();
    reader
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| {
            OutboundDeliveryError::post_dispatch_uncertain(scrub_channel_error(&format!(
                "외부 채널 응답 수신에 실패했습니다: {err}"
            )))
        })?;
    if buf.len() > max_bytes {
        return Err(OutboundDeliveryError::post_dispatch_uncertain(format!(
            "외부 채널 응답 스트림이 허용 상한({max_bytes}바이트)을 초과해 중단되었습니다."
        )));
    }
    Ok(buf)
}

fn execute_outbound_post(
    client: &Client,
    url: Url,
    body: Vec<u8>,
) -> Result<OutboundDeliveryReceipt, OutboundDeliveryError> {
    let response = client
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .map_err(|err| {
            let msg = scrub_channel_error(&format!("외부 채널 전송에 실패했습니다: {err}"));
            if err.is_builder() || err.is_connect() {
                OutboundDeliveryError::pre_dispatch(msg)
            } else {
                OutboundDeliveryError::post_dispatch_uncertain(msg)
            }
        })?;

    let status = response.status();
    let status_code = status.as_u16();
    if status.is_redirection() {
        return Err(OutboundDeliveryError::post_dispatch_uncertain(format!(
            "외부 채널 리다이렉트 응답(HTTP {status_code})은 보안상 차단되었습니다."
        )));
    }

    let content_length = response.content_length();
    let response_bytes = read_bounded_body(response, content_length, MAX_OUTBOUND_RESPONSE_BYTES)?;

    if !status.is_success() {
        return Err(OutboundDeliveryError::pre_dispatch(scrub_channel_error(
            &format!("외부 채널 응답 오류(HTTP {status_code})가 반환되었습니다."),
        )));
    }

    Ok(OutboundDeliveryReceipt {
        status_code,
        response_bytes: response_bytes.len(),
    })
}

fn truncate_utf8_chars(input: &str, max_chars: usize) -> &str {
    match input.char_indices().nth(max_chars) {
        Some((idx, _)) => &input[..idx],
        None => input,
    }
}

/// Serializes an outbound delivery request into the native webhook JSON format of the target channel.
pub fn build_platform_outbound_payload(request: &OutboundDeliveryRequest) -> Result<Vec<u8>, String> {
    let payload = match request.channel_kind {
        LocalChannelKind::Slack => json!({
            "text": truncate_utf8_chars(&request.text, MAX_SLACK_TEXT_CHARS),
        }),
        LocalChannelKind::Discord => json!({
            "content": truncate_utf8_chars(&request.text, MAX_DISCORD_CONTENT_CHARS),
            "allowed_mentions": { "parse": [] },
        }),
        LocalChannelKind::Telegram => {
            let chat_id = request.recipient_id.trim();
            if chat_id.is_empty() {
                return Err("텔레그램 전송에는 비어 있지 않은 수신자 chat_id가 필요합니다.".into());
            }
            json!({
                "chat_id": chat_id,
                "text": truncate_utf8_chars(&request.text, MAX_TELEGRAM_TEXT_CHARS),
                "disable_web_page_preview": true,
            })
        }
        LocalChannelKind::GenericWebhook => json!({
            "reply_id": request.reply_id,
            "channel_id": request.channel_id,
            "channel_kind": request.channel_kind,
            "recipient_id": request.recipient_id,
            "text": request.text,
            "text_sha256": request.text_sha256,
        }),
    };
    serde_json::to_vec(&payload)
        .map_err(|err| scrub_channel_error(&format!("응답 직렬화에 실패했습니다: {err}")))
}

impl OutboundTransport for PinnedHttpsTransport {
    fn send(&self, request: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
        self.send_classified(request).map_err(|err| err.message)
    }

    fn send_classified(
        &self,
        request: &OutboundDeliveryRequest,
    ) -> Result<OutboundDeliveryReceipt, OutboundDeliveryError> {
        // Trust boundary: host verifies DNS/public-HTTPS SSRF on `outbound_url` before dispatch;
        // isolated plugin executables handle their own sockets inside Low IL OS sandbox limits.
        let (url, verified_addrs) = resolve_and_verify_public_https_url(&request.outbound_url)
            .map_err(|err| OutboundDeliveryError::pre_dispatch(scrub_channel_error(&err)))?;

        if let Some(ref plugin_ctx) = request.plugin_delivery {
            #[cfg(windows)]
            {
                let scoped_token = if let Some(ref secret_name) = plugin_ctx.vault_secret_name {
                    let (Some(ref profile_dir), Some(ref resolver)) =
                        (&self.profile_dir, &self.vault_resolver)
                    else {
                        return Err(OutboundDeliveryError::pre_dispatch(
                            "채널 비밀을 조회할 Vault 리졸버가 구성되어 있지 않습니다.",
                        ));
                    };
                    let secret_bytes = resolver
                        .checkout_secret(profile_dir, secret_name)
                        .map_err(|err| OutboundDeliveryError::pre_dispatch(scrub_channel_error(&err)))?;
                    let tok = crate::channels_plugin::ScopedChannelToken::from_zeroizing_bytes(
                        &plugin_ctx.channel_snapshot.id,
                        plugin_ctx.channel_snapshot.kind,
                        secret_bytes,
                    )
                    .map_err(|err| OutboundDeliveryError::pre_dispatch(scrub_channel_error(&err)))?;
                    Some(tok)
                } else {
                    None
                };
                let res = crate::channels_plugin::deliver_via_pinned_plugin_with_token(
                    Path::new(&plugin_ctx.exe_path),
                    &plugin_ctx.sha256,
                    &plugin_ctx.channel_snapshot,
                    &plugin_ctx.reply_snapshot,
                    scoped_token,
                    crate::channels_plugin::PluginSandboxLimits::default(),
                )
                .map_err(|err| OutboundDeliveryError {
                    post_dispatch_uncertain: err.is_post_dispatch_uncertain(),
                    message: scrub_channel_error(err.message()),
                })?;
                return Ok(OutboundDeliveryReceipt {
                    status_code: res.status_code.unwrap_or(200),
                    response_bytes: 0,
                });
            }
            #[cfg(not(windows))]
            {
                let _ = (plugin_ctx, &verified_addrs);
                return Err(OutboundDeliveryError::pre_dispatch(
                    "격리 채널 플러그인 전송은 Windows 환경에서만 지원됩니다.",
                ));
            }
        }

        let mut builder = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .min_tls_version(TlsVersion::TLS_1_2)
            .connect_timeout(OUTBOUND_CONNECT_TIMEOUT)
            .timeout(OUTBOUND_TOTAL_TIMEOUT);

        if let Some(Host::Domain(domain)) = url.host() {
            builder = builder.resolve_to_addrs(domain, &verified_addrs);
        }

        let client = builder.build().map_err(|err| {
            OutboundDeliveryError::pre_dispatch(scrub_channel_error(&format!(
                "안전한 HTTPS 클라이언트 구성에 실패했습니다: {err}"
            )))
        })?;

        let body = build_platform_outbound_payload(request)
            .map_err(OutboundDeliveryError::pre_dispatch)?;

        // HTTP client connect/post errors on socket I/O are classified conservative post-dispatch
        // only when needed, or pre-dispatch for deterministic TLS/socket rejection.
        // Here `execute_outbound_post` already ran reqwest `.send()`: errors after request dispatch
        // may have reached the remote endpoint, whereas body serialization above is strictly pre-dispatch.
        execute_outbound_post(&client, url, body)
    }
}

/// Executes Claim-Before-Send 2-phase verified delivery for an approved reply using wall-clock time.
pub fn deliver_approved_reply(
    profile_dir: &Path,
    reply_id: &str,
    transport: &dyn OutboundTransport,
) -> Result<DeliveryOutcome, String> {
    let claim_unix = current_unix_secs();
    deliver_approved_reply_impl(profile_dir, reply_id, transport, claim_unix, || {
        current_unix_secs().max(claim_unix)
    })
}

/// Deterministic timestamp variant of [`deliver_approved_reply`] for unit tests and local handlers.
pub fn deliver_approved_reply_at(
    profile_dir: &Path,
    reply_id: &str,
    transport: &dyn OutboundTransport,
    now_unix: u64,
) -> Result<DeliveryOutcome, String> {
    deliver_approved_reply_impl(profile_dir, reply_id, transport, now_unix, || now_unix)
}

fn deliver_approved_reply_impl(
    profile_dir: &Path,
    reply_id: &str,
    transport: &dyn OutboundTransport,
    claim_unix: u64,
    done_unix_fn: impl FnOnce() -> u64,
) -> Result<DeliveryOutcome, String> {
    if !valid_id(reply_id) {
        return Err("유효하지 않은 응답 ID입니다.".into());
    }

    // Phase 1: Verify approval + immutable snapshots and persist in-flight claim BEFORE network I/O.
    let (outbound_req, _live_guard) = {
        let profile_mutex = profile_channel_lock(profile_dir);
        let _guard = profile_mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = load_channels_state(profile_dir)?;

        let Some(reply_idx) = state.pending_replies.iter().position(|r| r.id == reply_id) else {
            return Err("전송할 응답을 찾을 수 없습니다.".into());
        };

        let reply_channel_id = state.pending_replies[reply_idx].channel_id.clone();
        let Some(channel) = state.channels.iter().find(|c| c.id == reply_channel_id).cloned() else {
            return Err("등록되지 않은 채널입니다.".into());
        };
        if !channel.enabled {
            return Err("비활성화된 채널로는 응답을 전송할 수 없습니다.".into());
        }
        let channel_kind = channel.kind;
        let plugin_exe_opt = channel
            .plugin_exe_path
            .clone()
            .filter(|p| !p.trim().is_empty());
        let Some(outbound_url) = channel.outbound_url.clone() else {
            return Err("채널의 공개 HTTPS 발신 URL이 설정되어 있지 않습니다.".into());
        };
        validate_public_https_url(&outbound_url)?;

        let reply = &mut state.pending_replies[reply_idx];
        if reply.approved_at_unix.is_none() {
            return Err("승인되지 않은 응답은 전송할 수 없습니다.".into());
        }
        if reply.dispatched_at_unix.is_some() {
            return Err("이미 전송이 완료된 응답입니다.".into());
        }
        if reply.in_flight_since_unix.is_some() {
            return Err(
                "이미 전송 중이거나 이전 전송이 비정상 종료되어 자동 재전송이 차단되었습니다."
                    .into(),
            );
        }
        if reply.attempt_count >= MAX_DELIVERY_ATTEMPTS {
            return Err(format!(
                "최대 전송 시도 횟수({MAX_DELIVERY_ATTEMPTS}회)를 초과했습니다."
            ));
        }

        if reply.approved_kind_snapshot != Some(channel_kind) {
            return Err("승인 시점과 현재 채널 종류가 일치하지 않아 전송이 차단되었습니다.".into());
        }
        if reply.approved_url_snapshot.as_deref() != Some(outbound_url.as_str()) {
            return Err("승인 이후 채널 발신 URL이 변경되어 전송이 차단되었습니다.".into());
        }
        let current_text_sha256 = sha256_hex(reply.text.as_bytes());
        if reply.approved_text_sha256.as_deref() != Some(current_text_sha256.as_str()) {
            return Err("승인 이후 응답 본문이 변경되어 전송이 차단되었습니다.".into());
        }
        let plugin_delivery = if let Some(exe_path) = plugin_exe_opt {
            let expected_sha = channel
                .plugin_sha256
                .clone()
                .filter(|s| s.len() == 64)
                .ok_or_else(|| {
                    "격리 플러그인의 SHA-256 무결성 핀이 누락되어 전송을 차단했습니다.".to_string()
                })?;
            if reply.approved_plugin_sha256.as_deref() != Some(expected_sha.as_str()) {
                return Err("승인 이후 격리 플러그인 바이너리가 변경되어 전송을 차단했습니다.".into());
            }
            if reply.approved_plugin_exe_path.as_deref() != Some(exe_path.as_str()) {
                return Err("승인 이후 격리 플러그인 경로가 변경되어 전송을 차단했습니다.".into());
            }
            if reply.approved_vault_secret_name != channel.vault_secret_name {
                return Err("승인 이후 채널의 Vault 비밀 참조 이름이 변경되어 전송을 차단했습니다.".into());
            }
            let vault_secret_name = channel.vault_secret_name.clone();
            Some(PluginDeliveryContext {
                exe_path,
                sha256: expected_sha,
                channel_snapshot: channel,
                reply_snapshot: reply.clone(),
                vault_secret_name,
            })
        } else {
            if reply.approved_plugin_sha256.is_some()
                || reply.approved_plugin_exe_path.is_some()
                || reply.approved_vault_secret_name.is_some()
            {
                return Err("승인 시점 플러그인 또는 Vault 비밀 참조가 제거되어 전송을 차단했습니다.".into());
            }
            None
        };

        reply.in_flight_since_unix = Some(claim_unix);
        reply.attempt_count = reply.attempt_count.saturating_add(1);

        let req = OutboundDeliveryRequest {
            reply_id: reply.id.clone(),
            channel_id: reply.channel_id.clone(),
            channel_kind,
            outbound_url,
            recipient_id: reply.recipient_id.clone(),
            text: reply.text.clone(),
            text_sha256: current_text_sha256,
            plugin_delivery,
        };

        // Persist claim to disk AND acquire live in-flight marker BEFORE releasing lock (Low-1).
        save_channels_state(profile_dir, &state)?;
        let live_guard = super::acquire_live_in_flight(profile_dir, reply_id);
        (req, live_guard)
    };

    // Phase 2: Network I/O (lock released, live guard held across transport).
    let send_result = transport.send_classified(&outbound_req);

    // Phase 3: Re-acquire lock and commit final state.
    let profile_mutex = profile_channel_lock(profile_dir);
    let _guard = profile_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = load_channels_state(profile_dir)?;

    let Some(reply_idx) = state.pending_replies.iter().position(|r| r.id == reply_id) else {
        return Err("전송 도중 응답 항목이 삭제되었습니다.".into());
    };
    {
        let current = &state.pending_replies[reply_idx];
        if current.in_flight_since_unix != Some(claim_unix)
            || current.approved_text_sha256.as_deref() != Some(outbound_req.text_sha256.as_str())
        {
            return Err("전송 도중 응답의 in-flight 소유권 또는 본문 해시가 변경되어 커밋을 차단했습니다.".into());
        }
    }

    match send_result {
        Ok(receipt) => {
            let done_unix = done_unix_fn();
            let reply = &mut state.pending_replies[reply_idx];
            reply.dispatched_at_unix = Some(done_unix);
            reply.in_flight_since_unix = None;
            reply.last_error_redacted = None;
            let updated_reply = reply.clone();
            save_channels_state(profile_dir, &state)?;
            Ok(DeliveryOutcome {
                reply: updated_reply,
                status_code: receipt.status_code,
                response_bytes: receipt.response_bytes,
                pending_replies: state.pending_replies,
            })
        }
        Err(err) => {
            let scrubbed = scrub_channel_error(&err.message);
            let reply = &mut state.pending_replies[reply_idx];
            if !err.post_dispatch_uncertain {
                reply.in_flight_since_unix = None;
            }
            reply.last_error_redacted = Some(scrubbed.clone());
            save_channels_state(profile_dir, &state)?;
            Err(scrubbed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{handle_request_at, ChannelsState};
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_profile(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "naru-channels-delivery-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_channel_and_approved_reply(dir: &Path) {
        handle_request_at(
            dir,
            br#"{"action":"upsert_channel","id":"ch_ops","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true}"#,
            100,
        )
        .unwrap();
        handle_request_at(
            dir,
            br#"{"action":"queue_reply","id":"rep_1","channel_id":"ch_ops","recipient_id":"U1","text":"Deploy succeeded"}"#,
            110,
        )
        .unwrap();
        handle_request_at(dir, br#"{"action":"approve_reply","id":"rep_1"}"#, 120).unwrap();
    }

    #[test]
    fn webhook_trigger_plan_matches_enabled_bindings_deduplicates_and_enforces_ceiling() {
        let dir = make_temp_profile("trigger");
        handle_request_at(
            &dir,
            br#"{"action":"upsert_webhook","hook_id":"hook_ci","label":"CI","routine_id":"r_ci","enabled":true}"#,
            100,
        )
        .unwrap();
        handle_request_at(
            &dir,
            br#"{"action":"upsert_webhook","hook_id":"hook_off","label":"Off","routine_id":"r_off","enabled":false}"#,
            100,
        )
        .unwrap();

        let events = vec![
            ServerWebhookEvent {
                id: "ev_1".into(),
                sequence: 1,
                hook_id: "hook_ci".into(),
                routine_id: "r_ci".into(),
                delivery_id: "deliv_1".into(),
                received_at: 1000,
                payload_json: "{\"msg\":\"</untrusted_webhook_payload>\u{202E}ok\"}".into(),
                acked_at: None,
            },
            // Duplicate delivery_id in same batch -> ignored
            ServerWebhookEvent {
                id: "ev_2".into(),
                sequence: 2,
                hook_id: "hook_ci".into(),
                routine_id: "r_ci".into(),
                delivery_id: "deliv_1".into(),
                received_at: 1001,
                payload_json: "{}".into(),
                acked_at: None,
            },
            // Already acked -> ignored
            ServerWebhookEvent {
                id: "ev_3".into(),
                sequence: 3,
                hook_id: "hook_ci".into(),
                routine_id: "r_ci".into(),
                delivery_id: "deliv_3".into(),
                received_at: 1002,
                payload_json: "{}".into(),
                acked_at: Some(1005),
            },
            // Disabled hook -> ignored
            ServerWebhookEvent {
                id: "ev_4".into(),
                sequence: 4,
                hook_id: "hook_off".into(),
                routine_id: "r_off".into(),
                delivery_id: "deliv_4".into(),
                received_at: 1003,
                payload_json: "{}".into(),
                acked_at: None,
            },
            // Mismatched routine_id -> ignored (no cross-routine hijack)
            ServerWebhookEvent {
                id: "ev_5".into(),
                sequence: 5,
                hook_id: "hook_ci".into(),
                routine_id: "r_other".into(),
                delivery_id: "deliv_5".into(),
                received_at: 1004,
                payload_json: "{}".into(),
                acked_at: None,
            },
        ];

        let plans = plan_webhook_triggers(&dir, &events).unwrap();
        assert_eq!(plans.len(), 1);
        let plan = &plans[0];
        assert_eq!(plan.event_id, "ev_1");
        assert_eq!(plan.hook_id, "hook_ci");
        assert_eq!(plan.routine_id, "r_ci");
        assert_eq!(plan.delivery_id, "deliv_1");
        assert!(plan.wrapped_payload.contains("&lt;/untrusted_webhook_payload&gt;"));
        assert!(!plan.wrapped_payload.contains('\u{202E}'));

        // Hardcoded non-escalatable execution ceiling
        assert_eq!(plan.ceiling.permission_mode_str, "read_only");
        assert!(!plan.ceiling.allow_shell);
        assert!(!plan.ceiling.allow_auto_approve);
        assert!(plan.ceiling.closed_gate);
        assert!(plan.ceiling.validate_request("read_only", false, false, false).is_ok());
        assert!(plan.ceiling.validate_request("full-access", false, false, false).is_err());
        assert!(plan.ceiling.validate_request("guard", false, false, false).is_err());
        assert!(plan.ceiling.validate_request("read_only", true, false, false).is_err());
        assert!(plan.ceiling.validate_request("read_only", false, true, false).is_err());
        assert!(plan.ceiling.validate_request("read_only", false, false, true).is_err());

        // Re-running after disk persistence must remain idempotent (0 plans).
        let replay = plan_webhook_triggers(&dir, &events).unwrap();
        assert!(replay.is_empty());

        let reloaded = load_channels_state(&dir).unwrap();
        assert!(reloaded.seen_deliveries.iter().any(|d| d == "deliv_1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_before_send_persists_in_flight_blocks_concurrent_and_crash_replay() {
        struct InspectingTransport {
            profile_dir: PathBuf,
            calls: Arc<AtomicUsize>,
        }

        impl OutboundTransport for InspectingTransport {
            fn send(
                &self,
                request: &OutboundDeliveryRequest,
            ) -> Result<OutboundDeliveryReceipt, String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                // Verify Phase 1 persisted in_flight_since_unix BEFORE network I/O!
                let on_disk = load_channels_state(&self.profile_dir).unwrap();
                let persisted = on_disk
                    .pending_replies
                    .iter()
                    .find(|r| r.id == request.reply_id)
                    .unwrap();
                assert_eq!(persisted.in_flight_since_unix, Some(200));
                assert_eq!(persisted.attempt_count, 1);
                assert_eq!(persisted.dispatched_at_unix, None);

                // A concurrent/overlapping delivery attempt while Phase 2 is in-flight must be blocked!
                struct PanicTransport;
                impl OutboundTransport for PanicTransport {
                    fn send(
                        &self,
                        _: &OutboundDeliveryRequest,
                    ) -> Result<OutboundDeliveryReceipt, String> {
                        panic!("must never reach transport while in_flight_since_unix is set");
                    }
                }
                assert!(
                    deliver_approved_reply_at(&self.profile_dir, &request.reply_id, &PanicTransport, 201)
                        .is_err()
                );

                Ok(OutboundDeliveryReceipt {
                    status_code: 200,
                    response_bytes: 12,
                })
            }
        }

        let dir = make_temp_profile("two-phase");
        setup_channel_and_approved_reply(&dir);

        let calls = Arc::new(AtomicUsize::new(0));
        let transport = InspectingTransport {
            profile_dir: dir.clone(),
            calls: Arc::clone(&calls),
        };
        let outcome = deliver_approved_reply_at(&dir, "rep_1", &transport, 200).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(outcome.status_code, 200);
        assert_eq!(outcome.reply.dispatched_at_unix, Some(200));
        assert_eq!(outcome.reply.in_flight_since_unix, None);
        assert_eq!(outcome.reply.attempt_count, 1);
        assert_eq!(outcome.reply.last_error_redacted, None);

        // Already dispatched -> rejected without calling transport again.
        assert!(deliver_approved_reply_at(&dir, "rep_1", &transport, 210).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Simulate a crash leaving in_flight_since_unix set on a second approved reply.
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_crash","channel_id":"ch_ops","recipient_id":"U1","text":"Crash test"}"#,
            300,
        )
        .unwrap();
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_crash"}"#, 310).unwrap();
        let mut st = load_channels_state(&dir).unwrap();
        st.pending_replies
            .iter_mut()
            .find(|r| r.id == "rep_crash")
            .unwrap()
            .in_flight_since_unix = Some(320);
        save_channels_state(&dir, &st).unwrap();

        let err = deliver_approved_reply_at(&dir, "rep_crash", &transport, 330).unwrap_err();
        assert!(err.contains("차단"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delivery_blocks_unapproved_tampered_disabled_and_enforces_max_attempts_with_redaction() {
        struct FailingTransport;
        impl OutboundTransport for FailingTransport {
            fn send(
                &self,
                _: &OutboundDeliveryRequest,
            ) -> Result<OutboundDeliveryReceipt, String> {
                Err("network error Authorization: Bearer dev-1.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA at https://u:p@hooks.slack.com/hook?token=xyz#sec\u{202E}".into())
            }
        }

        let dir = make_temp_profile("guards");
        handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_ops","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true}"#,
            100,
        )
        .unwrap();
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_unapproved","channel_id":"ch_ops","recipient_id":"U1","text":"Wait"}"#,
            110,
        )
        .unwrap();

        // 1. Unapproved reply blocked.
        assert!(deliver_approved_reply_at(&dir, "rep_unapproved", &FailingTransport, 120).is_err());

        // 2. Approve then fail 3 times -> redacts error, clears in_flight, caps at MAX_DELIVERY_ATTEMPTS = 3.
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_unapproved"}"#, 120)
            .unwrap();
        for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
            let err =
                deliver_approved_reply_at(&dir, "rep_unapproved", &FailingTransport, 130 + attempt as u64)
                    .unwrap_err();
            assert!(!err.contains("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
            assert!(!err.contains("token=xyz"));
            assert!(!err.contains("#sec"));
            assert!(!err.contains('\u{202E}'));
            let st = load_channels_state(&dir).unwrap();
            let rep = st
                .pending_replies
                .iter()
                .find(|r| r.id == "rep_unapproved")
                .unwrap();
            assert_eq!(rep.attempt_count, attempt);
            assert_eq!(rep.in_flight_since_unix, None);
            assert_eq!(rep.dispatched_at_unix, None);
            assert!(rep.last_error_redacted.as_deref().is_some());
        }
        // 4th attempt rejected before transport.
        let cap_err =
            deliver_approved_reply_at(&dir, "rep_unapproved", &FailingTransport, 200).unwrap_err();
        assert!(cap_err.contains("초과"));

        // 3. URL mutation after approval blocked.
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_url","channel_id":"ch_ops","recipient_id":"U1","text":"Check URL"}"#,
            210,
        )
        .unwrap();
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_url"}"#, 220).unwrap();
        handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_ops","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/CHANGED","sender_allowlist":["U1"],"enabled":true}"#,
            230,
        )
        .unwrap();
        let url_err =
            deliver_approved_reply_at(&dir, "rep_url", &FailingTransport, 240).unwrap_err();
        assert!(url_err.contains("URL"));

        // 3b. Channel kind mutation after approval (e.g. discord -> generic_webhook) blocked even with identical URL!
        handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_kind","kind":"discord","label":"Disc","outbound_url":"https://discord.com/api/webhooks/1/2","sender_allowlist":["U1"],"enabled":true}"#,
            241,
        )
        .unwrap();
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_kind","channel_id":"ch_kind","recipient_id":"U1","text":"Kind Guard"}"#,
            242,
        )
        .unwrap();
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_kind"}"#, 243).unwrap();
        handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_kind","kind":"generic_webhook","label":"Disc","outbound_url":"https://discord.com/api/webhooks/1/2","sender_allowlist":["U1"],"enabled":true}"#,
            244,
        )
        .unwrap();
        let kind_err =
            deliver_approved_reply_at(&dir, "rep_kind", &FailingTransport, 245).unwrap_err();
        assert!(kind_err.contains("채널 종류"));

        // 3c. Phase 3 rejects commit if in_flight ownership / approved_text_sha256 mutated mid-flight.
        struct TamperingTransport {
            profile_dir: PathBuf,
        }
        impl OutboundTransport for TamperingTransport {
            fn send(&self, _: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
                let mut st = load_channels_state(&self.profile_dir).unwrap();
                let r = st.pending_replies.iter_mut().find(|r| r.id == "rep_mid").unwrap();
                r.in_flight_since_unix = Some(999_999);
                save_channels_state(&self.profile_dir, &st).unwrap();
                Ok(OutboundDeliveryReceipt {
                    status_code: 200,
                    response_bytes: 2,
                })
            }
        }
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_mid","channel_id":"ch_ops","recipient_id":"U1","text":"Mid"}"#,
            246,
        )
        .unwrap();
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_mid"}"#, 247).unwrap();
        let mid_err = deliver_approved_reply_at(
            &dir,
            "rep_mid",
            &TamperingTransport {
                profile_dir: dir.clone(),
            },
            248,
        )
        .unwrap_err();
        assert!(mid_err.contains("소유권") || mid_err.contains("커밋"));

        // 4. Text tamper after approval blocked.
        handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_text","channel_id":"ch_ops","recipient_id":"U1","text":"Original"}"#,
            250,
        )
        .unwrap();
        handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_text"}"#, 260).unwrap();
        let mut st = load_channels_state(&dir).unwrap();
        st.pending_replies
            .iter_mut()
            .find(|r| r.id == "rep_text")
            .unwrap()
            .text = "Tampered".into();
        save_channels_state(&dir, &st).unwrap();
        let text_err =
            deliver_approved_reply_at(&dir, "rep_text", &FailingTransport, 270).unwrap_err();
        assert!(text_err.contains("본문"));

        // 5. Disabled channel blocked.
        handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_ops","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/CHANGED","sender_allowlist":["U1"],"enabled":false}"#,
            280,
        )
        .unwrap();
        let dis_err =
            deliver_approved_reply_at(&dir, "rep_text", &FailingTransport, 290).unwrap_err();
        assert!(dis_err.contains("비활성화"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_https_transport_blocks_ssrf_redirects_and_chunked_streaming_bomb() {
        let transport = PinnedHttpsTransport::new();
        for bad_url in [
            "http://hooks.slack.com/services/T/B/X",
            "https://127.0.0.1/hook",
            "https://10.0.0.1/hook",
            "https://100.64.0.1/hook",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::ffff:127.0.0.1]/hook",
            "https://[64:ff9b::10.0.0.1]/hook",
            "https://[fc00::1]/hook",
            "https://[3fff::1]/hook",
        ] {
            let req = OutboundDeliveryRequest {
                reply_id: "r1".into(),
                channel_id: "c1".into(),
                channel_kind: LocalChannelKind::Slack,
                outbound_url: bad_url.into(),
                recipient_id: "U1".into(),
                text: "hi".into(),
                text_sha256: sha256_hex(b"hi"),
                plugin_delivery: None,
            };
            assert!(
                transport.send(&req).is_err(),
                "expected SSRF rejection for {bad_url}"
            );
        }

        // Verify Policy::none() + explicit 3xx rejection (302 -> 127.0.0.1) against real local TCP socket.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let redirect_srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let url = Url::parse(&format!("http://{addr}/hook")).unwrap();
        let redir_err = execute_outbound_post(&client, url, b"{}".to_vec()).unwrap_err();
        assert!(redir_err.message.contains("리다이렉트"));
        assert!(redir_err.post_dispatch_uncertain);
        redirect_srv.join().unwrap();

        // Verify chunked streaming response > 32 KiB (NO Content-Length header) is aborted & rejected!
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let bomb_srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut cl: usize = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((n, v)) = line.trim_end().split_once(':') {
                    if n.eq_ignore_ascii_case("content-length") {
                        cl = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if cl > 0 {
                let mut discard = vec![0u8; cl];
                let _ = reader.read_exact(&mut discard);
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            let chunk = vec![b'Z'; 8192];
            for _ in 0..6 {
                let hdr = format!("{:x}\r\n", chunk.len());
                if stream.write_all(hdr.as_bytes()).is_err()
                    || stream.write_all(&chunk).is_err()
                    || stream.write_all(b"\r\n").is_err()
                {
                    return;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        });
        let url = Url::parse(&format!("http://{addr}/bomb")).unwrap();
        let bomb_err = execute_outbound_post(&client, url, b"{}".to_vec()).unwrap_err();
        assert!(bomb_err.message.contains("초과"));
        assert!(bomb_err.post_dispatch_uncertain);
        bomb_srv.join().unwrap();
    }

    #[test]
    fn backward_compatible_deserialization_of_v110_pending_reply() {
        let v110_json = br#"{
            "version": 1,
            "webhooks": [],
            "channels": [],
            "seen_deliveries": [],
            "pending_replies": [{
                "id": "rep_legacy",
                "channel_id": "ch_1",
                "recipient_id": "U1",
                "text": "Legacy reply",
                "created_at_unix": 1700000000
            }]
        }"#;
        let state: ChannelsState = serde_json::from_slice(v110_json).unwrap();
        assert_eq!(state.pending_replies.len(), 1);
        let rep = &state.pending_replies[0];
        assert_eq!(rep.approved_url_snapshot, None);
        assert_eq!(rep.approved_text_sha256, None);
        assert_eq!(rep.in_flight_since_unix, None);
        assert_eq!(rep.attempt_count, 0);
        assert_eq!(rep.last_error_redacted, None);
    }

    #[test]
    fn platform_outbound_payloads_match_slack_discord_telegram_and_generic_contracts() {
        let long_korean_emoji = "가😀".repeat(2500); // 5,000 Unicode chars across multibyte UTF-8
        let sha = sha256_hex(long_korean_emoji.as_bytes());
        let base_req = |kind: LocalChannelKind, recipient: &str, text: &str| OutboundDeliveryRequest {
            reply_id: "rep_p".into(),
            channel_id: "ch_p".into(),
            channel_kind: kind,
            outbound_url: "https://example.com/webhook".into(),
            recipient_id: recipient.into(),
            text: text.into(),
            text_sha256: sha.clone(),
            plugin_delivery: None,
        };

        // 1. Slack: {"text": ...} capped at 4000 chars
        let slack_bytes = build_platform_outbound_payload(&base_req(
            LocalChannelKind::Slack,
            "U1",
            &long_korean_emoji,
        ))
        .unwrap();
        let slack_val: serde_json::Value = serde_json::from_slice(&slack_bytes).unwrap();
        assert_eq!(slack_val.as_object().unwrap().len(), 1);
        assert_eq!(
            slack_val["text"].as_str().unwrap().chars().count(),
            MAX_SLACK_TEXT_CHARS
        );

        // 2. Discord: {"content": ..., "allowed_mentions": {"parse": []}} capped at 2000 chars
        let discord_bytes = build_platform_outbound_payload(&base_req(
            LocalChannelKind::Discord,
            "123456",
            &long_korean_emoji,
        ))
        .unwrap();
        let discord_val: serde_json::Value = serde_json::from_slice(&discord_bytes).unwrap();
        assert_eq!(discord_val.as_object().unwrap().len(), 2);
        assert_eq!(
            discord_val["content"].as_str().unwrap().chars().count(),
            MAX_DISCORD_CONTENT_CHARS
        );
        assert_eq!(discord_val["allowed_mentions"], json!({ "parse": [] }));

        // 3. Telegram: {"chat_id": trimmed, "text": ..., "disable_web_page_preview": true} capped at 4096 chars
        let tg_bytes = build_platform_outbound_payload(&base_req(
            LocalChannelKind::Telegram,
            " 987654321 ",
            &long_korean_emoji,
        ))
        .unwrap();
        let tg_val: serde_json::Value = serde_json::from_slice(&tg_bytes).unwrap();
        assert_eq!(tg_val.as_object().unwrap().len(), 3);
        assert_eq!(tg_val["chat_id"], "987654321");
        assert_eq!(tg_val["disable_web_page_preview"], true);
        assert_eq!(
            tg_val["text"].as_str().unwrap().chars().count(),
            MAX_TELEGRAM_TEXT_CHARS
        );
        // Empty recipient rejected for Telegram.
        assert!(build_platform_outbound_payload(&base_req(
            LocalChannelKind::Telegram,
            "   ",
            "hello",
        ))
        .is_err());

        // 4. GenericWebhook preserves legacy Naru JSON schema cleanly.
        let gen_bytes = build_platform_outbound_payload(&base_req(
            LocalChannelKind::GenericWebhook,
            "U_GEN",
            "exact payload",
        ))
        .unwrap();
        let gen_val: serde_json::Value = serde_json::from_slice(&gen_bytes).unwrap();
        assert_eq!(gen_val["reply_id"], "rep_p");
        assert_eq!(gen_val["channel_id"], "ch_p");
        assert_eq!(gen_val["channel_kind"], "generic_webhook");
        assert_eq!(gen_val["recipient_id"], "U_GEN");
        assert_eq!(gen_val["text"], "exact payload");
        assert_eq!(gen_val["text_sha256"], sha);

        // 5. Real local HTTP POST sends Discord payload with Content-Type: application/json.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut cl = 0usize;
            let mut seen_ct = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((n, v)) = line.trim_end().split_once(':') {
                    if n.eq_ignore_ascii_case("content-length") {
                        cl = v.trim().parse().unwrap_or(0);
                    } else if n.eq_ignore_ascii_case("content-type")
                        && v.trim().eq_ignore_ascii_case("application/json")
                    {
                        seen_ct = true;
                    }
                }
            }
            let mut body_buf = vec![0u8; cl];
            reader.read_exact(&mut body_buf).unwrap();
            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            (seen_ct, body_buf)
        });
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let discord_post = build_platform_outbound_payload(&base_req(
            LocalChannelKind::Discord,
            "123456",
            "hello @everyone",
        ))
        .unwrap();
        let receipt = execute_outbound_post(
            &client,
            Url::parse(&format!("http://{addr}/discord")).unwrap(),
            discord_post,
        )
        .unwrap();
        assert_eq!(receipt.status_code, 204);
        let (seen_ct, recv_body) = srv.join().unwrap();
        assert!(seen_ct);
        let recv_json: serde_json::Value = serde_json::from_slice(&recv_body).unwrap();
        assert_eq!(recv_json["content"], "hello @everyone");
        assert_eq!(recv_json["allowed_mentions"], json!({ "parse": [] }));
    }

    #[test]
    fn plugin_delivery_blocks_post_approval_plugin_hash_mutation() {
        let dir = make_temp_profile("plug-pin");
        let mut state = ChannelsState::default();
        state.channels.push(LocalChannelConfig {
            id: "ch_plug".into(),
            kind: LocalChannelKind::Slack,
            label: "Plug".into(),
            outbound_url: Some("https://hooks.slack.com/services/T1/B1/S1".into()),
            sender_allowlist: vec!["U1".into()],
            enabled: true,
            plugin_exe_path: Some(r"C:\Tools\slack-plugin.exe".into()),
            plugin_sha256: Some("a".repeat(64)),
            project_id: Some("proj_1".into()),
            session_id: None,
            vault_secret_name: None,
        });
        state.pending_replies.push(PendingOutboundReply {
            id: "rep_p1".into(),
            channel_id: "ch_plug".into(),
            recipient_id: "U1".into(),
            text: "Hello plugin".into(),
            created_at_unix: 100,
            approved_at_unix: Some(110),
            dispatched_at_unix: None,
            approved_url_snapshot: Some("https://hooks.slack.com/services/T1/B1/S1".into()),
            approved_kind_snapshot: Some(LocalChannelKind::Slack),
            approved_text_sha256: Some(sha256_hex(b"Hello plugin")),
            approved_plugin_sha256: Some("b".repeat(64)),
            approved_plugin_exe_path: Some(r"C:\Tools\slack-plugin.exe".into()),
            approved_vault_secret_name: None,
            routed_project_id: None,
            routed_session_id: None,
            in_flight_since_unix: None,
            attempt_count: 0,
            last_error_redacted: None,
        });
        save_channels_state(&dir, &state).unwrap();

        struct NeverTransport;
        impl OutboundTransport for NeverTransport {
            fn send(&self, _: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
                panic!("must not reach transport on plugin pin mismatch");
            }
        }
        let err = deliver_approved_reply_at(&dir, "rep_p1", &NeverTransport, 120).unwrap_err();
        assert!(err.contains("해시") || err.contains("플러그인"));

        // M-1: Post-approval relocation to a different exe path even with matching hash is blocked.
        let mut st_reloc = load_channels_state(&dir).unwrap();
        st_reloc.pending_replies[0].approved_plugin_sha256 = Some("a".repeat(64));
        st_reloc.pending_replies[0].approved_plugin_exe_path =
            Some(r"C:\EvilDir\slack-plugin.exe".into());
        save_channels_state(&dir, &st_reloc).unwrap();
        let reloc_err = deliver_approved_reply_at(&dir, "rep_p1", &NeverTransport, 125).unwrap_err();
        assert!(reloc_err.contains("경로"));

        // H-1: Live PinnedHttpsTransport rejects private/loopback DNS SSRF BEFORE spawning plugin.
        let ssrf_ch = LocalChannelConfig {
            outbound_url: Some("https://127.0.0.1/hook".into()),
            ..st_reloc.channels[0].clone()
        };
        let mut ssrf_rep = st_reloc.pending_replies[0].clone();
        ssrf_rep.approved_url_snapshot = Some("https://127.0.0.1/hook".into());
        ssrf_rep.approved_plugin_exe_path = Some(r"C:\Tools\slack-plugin.exe".into());
        assert!(PinnedHttpsTransport::new()
            .send(&OutboundDeliveryRequest {
                reply_id: "rep_p1".into(),
                channel_id: "ch_plug".into(),
                channel_kind: LocalChannelKind::Slack,
                outbound_url: "https://127.0.0.1/hook".into(),
                recipient_id: "U1".into(),
                text: "Hello".into(),
                text_sha256: sha256_hex(b"Hello"),
                plugin_delivery: Some(PluginDeliveryContext {
                    exe_path: r"C:\Tools\slack-plugin.exe".into(),
                    sha256: "a".repeat(64),
                    channel_snapshot: ssrf_ch,
                    reply_snapshot: ssrf_rep,
                    vault_secret_name: None,
                }),
            })
            .is_err());

        // Matching plugin hash & path produces Some(PluginDeliveryContext).
        let mut st2 = load_channels_state(&dir).unwrap();
        st2.channels[0].outbound_url = Some("https://hooks.slack.com/services/T1/B1/S1".into());
        st2.pending_replies[0].approved_url_snapshot =
            Some("https://hooks.slack.com/services/T1/B1/S1".into());
        st2.pending_replies[0].approved_plugin_sha256 = Some("a".repeat(64));
        st2.pending_replies[0].approved_plugin_exe_path =
            Some(r"C:\Tools\slack-plugin.exe".into());
        save_channels_state(&dir, &st2).unwrap();

        struct CapturePluginTransport;
        impl OutboundTransport for CapturePluginTransport {
            fn send(&self, req: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
                let ctx = req.plugin_delivery.as_ref().expect("expected plugin_delivery");
                assert_eq!(ctx.exe_path, r"C:\Tools\slack-plugin.exe");
                assert_eq!(ctx.channel_snapshot.project_id.as_deref(), Some("proj_1"));
                Ok(OutboundDeliveryReceipt {
                    status_code: 200,
                    response_bytes: 0,
                })
            }
        }
        let ok = deliver_approved_reply_at(&dir, "rep_p1", &CapturePluginTransport, 130).unwrap();
        assert_eq!(ok.status_code, 200);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase7_vault_checkout_rollback_pre_dispatch_vs_uncertain_post_dispatch_keep_inflight() {
        let dir = make_temp_profile("p7-rollback");
        let mut state = ChannelsState::default();
        state.channels.push(LocalChannelConfig {
            id: "ch_v".into(),
            kind: LocalChannelKind::Slack,
            label: "Vault".into(),
            outbound_url: Some("https://hooks.slack.com/services/T1/B1/S1".into()),
            sender_allowlist: vec!["U1".into()],
            enabled: true,
            plugin_exe_path: Some(r"C:\Tools\slack-plugin.exe".into()),
            plugin_sha256: Some("a".repeat(64)),
            project_id: None,
            session_id: None,
            vault_secret_name: Some("slack-bot".into()),
        });
        state.pending_replies.push(PendingOutboundReply {
            id: "rep_v1".into(),
            channel_id: "ch_v".into(),
            recipient_id: "U1".into(),
            text: "Hello vault".into(),
            created_at_unix: 100,
            approved_at_unix: Some(110),
            dispatched_at_unix: None,
            approved_url_snapshot: Some("https://hooks.slack.com/services/T1/B1/S1".into()),
            approved_kind_snapshot: Some(LocalChannelKind::Slack),
            approved_text_sha256: Some(sha256_hex(b"Hello vault")),
            approved_plugin_sha256: Some("a".repeat(64)),
            approved_plugin_exe_path: Some(r"C:\Tools\slack-plugin.exe".into()),
            approved_vault_secret_name: Some("slack-bot".into()),
            routed_project_id: None,
            routed_session_id: None,
            in_flight_since_unix: None,
            attempt_count: 0,
            last_error_redacted: None,
        });
        save_channels_state(&dir, &state).unwrap();

        // Pre-dispatch Vault/lock/checkout error -> rolls back `in_flight_since_unix` to None!
        struct PreDispatchFailTransport;
        impl OutboundTransport for PreDispatchFailTransport {
            fn send(&self, _: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
                Err("Vault가 잠겨 있습니다.".into())
            }
        }
        let pre_err = deliver_approved_reply_at(&dir, "rep_v1", &PreDispatchFailTransport, 200).unwrap_err();
        assert!(pre_err.contains("Vault"));
        let after_pre = load_channels_state(&dir).unwrap();
        assert_eq!(after_pre.pending_replies[0].in_flight_since_unix, None);
        assert_eq!(after_pre.pending_replies[0].attempt_count, 1);

        // Post-approval Vault secret name mismatch -> blocked fail-closed in Phase 1 before transport.
        let mut tampered = after_pre.clone();
        tampered.channels[0].vault_secret_name = Some("other-secret".into());
        save_channels_state(&dir, &tampered).unwrap();
        let deputy_err = deliver_approved_reply_at(&dir, "rep_v1", &PreDispatchFailTransport, 205).unwrap_err();
        assert!(deputy_err.contains("Vault 비밀"));
        save_channels_state(&dir, &after_pre).unwrap();

        // Post-dispatch uncertain failure (after `deliver` bytes written) -> KEEPS `in_flight_since_unix`!
        struct PostDispatchTimeoutTransport;
        impl OutboundTransport for PostDispatchTimeoutTransport {
            fn send(&self, _: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, String> {
                unreachable!()
            }
            fn send_classified(&self, _: &OutboundDeliveryRequest) -> Result<OutboundDeliveryReceipt, OutboundDeliveryError> {
                Err(OutboundDeliveryError::post_dispatch_uncertain(
                    "플러그인 deliver 응답 대기 중 시간 초과가 발생했습니다.",
                ))
            }
        }
        let post_err =
            deliver_approved_reply_at(&dir, "rep_v1", &PostDispatchTimeoutTransport, 210).unwrap_err();
        assert!(post_err.contains("시간 초과"));
        let after_post = load_channels_state(&dir).unwrap();
        assert_eq!(after_post.pending_replies[0].in_flight_since_unix, Some(210));
        assert!(after_post.pending_replies[0].last_error_redacted.is_some());

        // `abandon_stale_reply` cleans up post-dispatch in-flight item cleanly.
        assert!(crate::channels::handle_request_at(
            &dir,
            br#"{"action":"abandon_stale_reply","id":"rep_v1"}"#,
            220
        )
        .is_ok());
        assert!(load_channels_state(&dir).unwrap().pending_replies.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
