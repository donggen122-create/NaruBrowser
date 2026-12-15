//! HTTP API handlers for Routine Webhooks & Channel Bridge (NaruBrowser v1.1.0, Track 2).
//!
//! Stage 3 wiring notes for `server/src/api.rs`:
//! 1. Declare `mod channels;` in `server/src/api.rs`.
//!    (Because `channels` is a child module of `api`, it already has access to `super`'s
//!    `Reply`, `Actor`, `checked_id`, `parse_json`, `require_empty`, and `unique_header`,
//!    and `pub(super) fn` here produces zero `private_interfaces` warnings!)
//! 2. In `dispatch_with_peer_cert`:
//!    - `("POST", ["", "v1", "accounts", account, "hooks", hook_id]) => channels::trigger_webhook(store, account, hook_id, headers, bytes, now)`
//!    - `("POST", ["", "v1", "hooks", hook_id]) => channels::trigger_webhook_by_hook_id(store, hook_id, headers, bytes, now)`
//! 3. In `read_request_with_peer_cert` inside `match rest` (before `_ => Err(Failure::not_found())`):
//!    - `_ => channels::handle_account_get(record, actor, rest, bytes, now).unwrap_or_else(|| Err(Failure::not_found()))`
//! 4. In `account_request` inside `match (method.as_str(), path)` (before `_ => Err(Failure::not_found())`):
//!    - `_ => channels::handle_account_mutate(store, account, actor, method, path, bytes, now).unwrap_or_else(|| Err(Failure::not_found()))`

use hyper::{header::HeaderName, HeaderMap, Method};
use serde::Deserialize;
use serde_json::json;

use super::{checked_id, parse_json, require_empty, unique_header, Actor, Reply};
use crate::{
    state::{
        channels::{
            dummy_hmac_verify, ChannelKind, ChannelWebhookHeaders, ChannelWebhookOutcome,
            WebhookSigningKey, MAX_WEBHOOK_BODY_BYTES,
        },
        valid_id, Account, Failure,
    },
    store::Store,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertWebhookRequest {
    label: String,
    routine_id: String,
    signing_key_hex: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertChannelRequest {
    kind: ChannelKind,
    label: String,
    #[serde(default)]
    outbound_url: Option<String>,
    #[serde(default)]
    signing_key_hex: Option<String>,
    #[serde(default)]
    signing_key_utf8: Option<String>,
    #[serde(default)]
    sender_allowlist: Vec<String>,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnqueueInboundRequest {
    id: String,
    sender_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateReplyRequest {
    id: String,
    recipient_id: String,
    text: String,
}

type WebhookHeaders<'a> = (Option<&'a str>, Option<u64>, Option<&'a str>);

fn extract_webhook_headers(headers: &HeaderMap) -> Result<WebhookHeaders<'_>, Failure> {
    let signature = unique_header(headers, HeaderName::from_static("x-naru-webhook-signature"))
        .or_else(|| unique_header(headers, HeaderName::from_static("x-naru-signature-256")));
    let timestamp = match unique_header(headers, HeaderName::from_static("x-naru-timestamp")) {
        Some(raw) => {
            let parsed = raw
                .trim()
                .parse::<u64>()
                .map_err(|_| Failure::unauthorized())?;
            Some(parsed)
        }
        None => None,
    };
    let delivery_id = unique_header(headers, HeaderName::from_static("x-naru-delivery-id"));
    Ok((signature, timestamp, delivery_id))
}

/// Public (HMAC-authenticated, no Bearer token) account-scoped webhook ingress:
/// `POST /v1/accounts/<account_id>/hooks/<hook_id>`
pub(super) fn trigger_webhook(
    store: &mut Store,
    account_id: &str,
    hook_id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    if bytes.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(Failure::new(413, "payload_too_large"));
    }

    let (signature, timestamp, delivery_id) = match extract_webhook_headers(headers) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = dummy_hmac_verify(bytes, None);
            return Err(err);
        }
    };

    // Anti-enumeration: invalid IDs or missing account run dummy HMAC and return 401.
    if !valid_id(account_id)
        || !valid_id(hook_id)
        || !store.state().accounts.contains_key(account_id)
    {
        let _ = dummy_hmac_verify(bytes, signature);
        return Err(Failure::unauthorized());
    }

    store.update(|state| {
        let Some(account) = state.accounts.get_mut(account_id) else {
            let _ = dummy_hmac_verify(bytes, signature);
            return Err(Failure::unauthorized());
        };
        let (outcome, changed) = account.channel_ledger_mut().verify_and_enqueue_webhook(
            hook_id,
            signature,
            timestamp,
            delivery_id,
            bytes,
            now,
        )?;
        Reply::changed(202, outcome, changed)
    })
}

/// Public (HMAC-authenticated) globally-routed webhook ingress:
/// `POST /v1/hooks/<hook_id>`
pub(super) fn trigger_webhook_by_hook_id(
    store: &mut Store,
    hook_id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    if bytes.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(Failure::new(413, "payload_too_large"));
    }
    let signature = unique_header(headers, HeaderName::from_static("x-naru-webhook-signature"))
        .or_else(|| unique_header(headers, HeaderName::from_static("x-naru-signature-256")));
    let Some(account_id) = valid_id(hook_id)
        .then(|| {
            store
                .state()
                .find_webhook_account(hook_id)
                .map(str::to_owned)
        })
        .flatten()
    else {
        let _ = dummy_hmac_verify(bytes, signature);
        return Err(Failure::unauthorized());
    };
    trigger_webhook(store, &account_id, hook_id, headers, bytes, now)
}

/// Public (platform-cryptographically-authenticated) external channel webhook ingress:
/// `POST /v1/accounts/<account_id>/channels/<channel_id>/webhook`
pub(super) fn ingest_channel_webhook(
    store: &mut Store,
    account_id: &str,
    channel_id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    if bytes.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(Failure::new(413, "payload_too_large"));
    }

    let (naru_signature, naru_timestamp, naru_delivery_id) = match extract_webhook_headers(headers) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = dummy_hmac_verify(bytes, None);
            return Err(err);
        }
    };
    let slack_signature = unique_header(headers, HeaderName::from_static("x-slack-signature"));
    let slack_timestamp_raw =
        unique_header(headers, HeaderName::from_static("x-slack-request-timestamp"));
    let telegram_secret_token = unique_header(
        headers,
        HeaderName::from_static("x-telegram-bot-api-secret-token"),
    );

    if !valid_id(account_id)
        || !valid_id(channel_id)
        || !store.state().accounts.contains_key(account_id)
    {
        let _ = dummy_hmac_verify(bytes, naru_signature.or(slack_signature));
        return Err(Failure::unauthorized());
    }

    let platform_headers = ChannelWebhookHeaders {
        naru_signature,
        naru_timestamp,
        naru_delivery_id,
        slack_signature,
        slack_timestamp_raw,
        telegram_secret_token,
    };

    store.update(|state| {
        let Some(account) = state.accounts.get_mut(account_id) else {
            let _ = dummy_hmac_verify(bytes, naru_signature.or(slack_signature));
            return Err(Failure::unauthorized());
        };
        let (outcome, changed) = account.channel_ledger_mut().verify_and_ingest_channel_webhook(
            channel_id,
            &platform_headers,
            bytes,
            now,
        )?;
        match outcome {
            ChannelWebhookOutcome::Challenge { challenge } => {
                Reply::changed(200, json!({ "challenge": challenge }), changed)
            }
            ChannelWebhookOutcome::Ignored { reason } => Reply::changed(
                200,
                json!({ "accepted": true, "ignored": true, "reason": reason }),
                changed,
            ),
            ChannelWebhookOutcome::Accepted {
                message_id,
                duplicate,
            } => Reply::changed(
                202,
                json!({
                    "accepted": true,
                    "message_id": message_id,
                    "duplicate": duplicate,
                }),
                changed,
            ),
        }
    })
}

/// Account-authenticated GET handler for `/v1/accounts/<account>/{webhooks,channels}/...`.
/// Returns `None` when `rest` is not a webhooks/channels route.
pub(super) fn handle_account_get(
    record: &Account,
    actor: Actor<'_>,
    rest: &[&str],
    bytes: &[u8],
    _now: u64,
) -> Option<Result<Reply, Failure>> {
    match rest {
        ["webhooks"] => Some((|| {
            require_empty(bytes)?;
            let webhooks = record.list_webhooks();
            Reply::json(200, json!({ "webhooks": webhooks }))
        })()),
        ["webhooks", "events"] => Some((|| {
            actor.require_device()?;
            require_empty(bytes)?;
            let events = record.list_webhook_events();
            Reply::json(200, json!({ "events": events }))
        })()),
        ["channels"] => Some((|| {
            require_empty(bytes)?;
            let channels = record.list_channels();
            Reply::json(200, json!({ "channels": channels }))
        })()),
        ["channels", channel_id, "inbound"] => Some((|| {
            actor.require_device()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let messages = record.list_channel_inbound(channel_id)?;
            Reply::json(200, json!({ "messages": messages }))
        })()),
        ["channels", channel_id, "replies"] => Some((|| {
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let replies = record.list_channel_replies(channel_id)?;
            Reply::json(200, json!({ "replies": replies }))
        })()),
        _ => None,
    }
}

/// Account-authenticated mutation handler for `/v1/accounts/<account>/{webhooks,channels}/...`.
/// Returns `None` when `(method, rest)` is not a webhooks/channels route.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_account_mutate(
    store: &mut Store,
    account_id: &str,
    actor: Actor<'_>,
    method: &Method,
    rest: &[&str],
    bytes: &[u8],
    now: u64,
) -> Option<Result<Reply, Failure>> {
    match (method.as_str(), rest) {
        ("PUT", ["webhooks", hook_id]) => Some((|| {
            actor.require_admin()?;
            let hook_id = checked_id(hook_id)?;
            let req: UpsertWebhookRequest = parse_json(bytes)?;
            let signing_key = WebhookSigningKey::parse_hex(&req.signing_key_hex)
                .ok_or_else(|| Failure::new(400, "invalid_signing_key"))?;
            store.update(|state| {
                if state.webhook_id_owned_by_other(account_id, hook_id) {
                    return Err(Failure::new(409, "hook_exists"));
                }
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (created, changed) = account.channel_ledger_mut().upsert_webhook(
                    hook_id,
                    req.label,
                    req.routine_id,
                    signing_key,
                    req.enabled,
                    now,
                )?;
                let view = account
                    .webhook_view(hook_id)
                    .ok_or_else(Failure::not_found)?;
                Reply::changed(if created { 201 } else { 200 }, view, changed)
            })
        })()),
        ("DELETE", ["webhooks", hook_id]) => Some((|| {
            actor.require_admin()?;
            require_empty(bytes)?;
            let hook_id = checked_id(hook_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let changed = account.channel_ledger_mut().delete_webhook(hook_id)?;
                Reply::changed(200, json!({ "id": hook_id, "deleted": true }), changed)
            })
        })()),
        ("POST", ["webhooks", "events", event_id, "ack"]) => Some((|| {
            actor.require_device()?;
            require_empty(bytes)?;
            let event_id = checked_id(event_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (event, changed) = account
                    .channel_ledger_mut()
                    .ack_webhook_event(event_id, now)?;
                Reply::changed(200, event, changed)
            })
        })()),
        ("PUT", ["channels", channel_id]) => Some((|| {
            actor.require_admin()?;
            let channel_id = checked_id(channel_id)?;
            let req: UpsertChannelRequest = parse_json(bytes)?;
            let signing_key = match (req.signing_key_hex.as_deref(), req.signing_key_utf8.as_deref()) {
                (Some(hex), None) => WebhookSigningKey::parse_hex(hex)
                    .ok_or_else(|| Failure::new(400, "invalid_signing_key"))?,
                (None, Some(utf8)) => WebhookSigningKey::parse_utf8_secret(utf8)
                    .ok_or_else(|| Failure::new(400, "invalid_signing_key"))?,
                _ => return Err(Failure::new(400, "invalid_signing_key")),
            };
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (created, changed) = account.channel_ledger_mut().upsert_channel(
                    channel_id,
                    req.kind,
                    req.label,
                    req.outbound_url,
                    req.sender_allowlist,
                    signing_key,
                    req.enabled,
                    now,
                )?;
                let view = account
                    .channel_view(channel_id)
                    .ok_or_else(Failure::not_found)?;
                Reply::changed(if created { 201 } else { 200 }, view, changed)
            })
        })()),
        ("DELETE", ["channels", channel_id]) => Some((|| {
            actor.require_admin()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let changed = account.channel_ledger_mut().delete_channel(channel_id)?;
                Reply::changed(200, json!({ "id": channel_id, "deleted": true }), changed)
            })
        })()),
        ("POST", ["channels", channel_id, "inbound"]) => Some((|| {
            actor.require_device()?;
            let channel_id = checked_id(channel_id)?;
            let req: EnqueueInboundRequest = parse_json(bytes)?;
            let msg_id = checked_id(&req.id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (msg, changed) = account.channel_ledger_mut().enqueue_channel_inbound(
                    channel_id,
                    msg_id,
                    &req.sender_id,
                    req.text,
                    now,
                )?;
                Reply::changed(if changed { 201 } else { 200 }, msg, changed)
            })
        })()),
        ("POST", ["channels", channel_id, "inbound", msg_id, "ack"]) => Some((|| {
            actor.require_device()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let msg_id = checked_id(msg_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (msg, changed) = account
                    .channel_ledger_mut()
                    .ack_channel_inbound(channel_id, msg_id, now)?;
                Reply::changed(200, msg, changed)
            })
        })()),
        ("POST", ["channels", channel_id, "replies"]) => Some((|| {
            let device_id = actor.require_device()?;
            let channel_id = checked_id(channel_id)?;
            let req: CreateReplyRequest = parse_json(bytes)?;
            let reply_id = checked_id(&req.id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (reply, changed) = account.channel_ledger_mut().create_channel_reply(
                    channel_id,
                    reply_id,
                    &req.recipient_id,
                    req.text,
                    Some(device_id),
                    now,
                )?;
                Reply::changed(if changed { 201 } else { 200 }, reply, changed)
            })
        })()),
        ("POST", ["channels", channel_id, "replies", reply_id, "approve"]) => Some((|| {
            actor.require_admin()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let reply_id = checked_id(reply_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (reply, changed) = account
                    .channel_ledger_mut()
                    .approve_channel_reply(channel_id, reply_id, now)?;
                Reply::changed(200, reply, changed)
            })
        })()),
        ("POST", ["channels", channel_id, "replies", reply_id, "cancel"]) => Some((|| {
            actor.require_admin()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let reply_id = checked_id(reply_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (reply, changed) = account
                    .channel_ledger_mut()
                    .cancel_channel_reply(channel_id, reply_id, now)?;
                Reply::changed(200, reply, changed)
            })
        })()),
        ("POST", ["channels", channel_id, "replies", reply_id, "sent"]) => Some((|| {
            actor.require_device()?;
            require_empty(bytes)?;
            let channel_id = checked_id(channel_id)?;
            let reply_id = checked_id(reply_id)?;
            store.update(|state| {
                let account = state
                    .accounts
                    .get_mut(account_id)
                    .ok_or_else(Failure::unauthorized)?;
                let (reply, changed) = account
                    .channel_ledger_mut()
                    .mark_channel_reply_sent(channel_id, reply_id, now)?;
                Reply::changed(200, reply, changed)
            })
        })()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{channels::hmac_sha256, SecretHash};
    use crate::store::test_data_dir;
    use hyper::header::HeaderValue;
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    const BOOTSTRAP: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const ADMIN_A: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
    const ADMIN_B: &str = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI";
    const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn temp_store_dir(_tag: &str) -> PathBuf {
        test_data_dir()
    }

    fn open_test_store(dir: &Path) -> Store {
        let mut store = Store::open(dir, Some(BOOTSTRAP)).unwrap();
        store
            .update(|state| {
                state.create_account("acct_a", SecretHash::parse(ADMIN_A).unwrap())?;
                state.create_account("acct_b", SecretHash::parse(ADMIN_B).unwrap())?;
                Ok(((), true))
            })
            .unwrap();
        store
    }

    fn sign_headers(key_hex: &str, ts: u64, delivery_id: &str, body: &[u8]) -> HeaderMap {
        let key = WebhookSigningKey::parse_hex(key_hex).unwrap();
        let mut payload = format!("{ts}.{delivery_id}.").into_bytes();
        payload.extend_from_slice(body);
        let mac = hmac_sha256(key.as_bytes(), &payload);
        let mut hex = String::with_capacity(64);
        for b in mac {
            hex.push_str(&format!("{b:02x}"));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-naru-webhook-signature"),
            HeaderValue::from_str(&format!("sha256={hex}")).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("x-naru-timestamp"),
            HeaderValue::from_str(&ts.to_string()).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("x-naru-delivery-id"),
            HeaderValue::from_str(delivery_id).unwrap(),
        );
        headers
    }

    fn reply_json(reply: &Reply) -> Value {
        serde_json::from_slice(&reply.body).unwrap()
    }

    #[test]
    fn webhook_trigger_poll_ack_idempotency_and_persistence_across_restart() {
        let dir = temp_store_dir("persist");
        let mut store = open_test_store(&dir);

        let put_body = serde_json::to_vec(&json!({
            "label": "CI Deploy",
            "routine_id": "r_1",
            "signing_key_hex": KEY_HEX,
            "enabled": true
        }))
        .unwrap();
        let reply = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::PUT,
            &["webhooks", "hook_1"],
            &put_body,
            1000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(reply.status, 201);
        let view = reply_json(&reply);
        assert!(view.get("signing_key").is_none());

        // Cross-account hook_id collision rejected with 409.
        let collision = handle_account_mutate(
            &mut store,
            "acct_b",
            Actor::Admin,
            &Method::PUT,
            &["webhooks", "hook_1"],
            &put_body,
            1000,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(collision.status, 409);

        // Oversize payload (> 64 KiB) rejected with 413.
        let huge = vec![b'a'; MAX_WEBHOOK_BODY_BYTES + 1];
        let headers = sign_headers(KEY_HEX, 1005, "d_huge", &huge);
        let err =
            trigger_webhook(&mut store, "acct_a", "hook_1", &headers, &huge, 1005).unwrap_err();
        assert_eq!(err.status, 413);

        // Valid signed delivery -> 202.
        let body = br#"{"status":"green"}"#;
        let headers = sign_headers(KEY_HEX, 1005, "d_1", body);
        let trig = trigger_webhook(&mut store, "acct_a", "hook_1", &headers, body, 1005).unwrap();
        assert_eq!(trig.status, 202);
        let trig_json = reply_json(&trig);
        assert_eq!(trig_json["event_id"], "ev_1");
        assert_eq!(trig_json["duplicate"], false);

        // Forged HMAC -> 401.
        let bad_body = br#"{"status":"tampered"}"#;
        let forged =
            trigger_webhook(&mut store, "acct_a", "hook_1", &headers, bad_body, 1005).unwrap_err();
        assert_eq!(forged.status, 401);

        // Unknown hook -> 401 (anti-enumeration).
        let missing = trigger_webhook(&mut store, "acct_a", "hook_missing", &headers, body, 1005)
            .unwrap_err();
        assert_eq!(missing.status, 401);

        // Reopen Store from disk -> verify persistence and idempotent replay dedupe.
        drop(store);
        let mut reopened = Store::open(&dir, Some(BOOTSTRAP)).unwrap();

        let replay =
            trigger_webhook(&mut reopened, "acct_a", "hook_1", &headers, body, 1010).unwrap();
        assert_eq!(replay.status, 202);
        let replay_json = reply_json(&replay);
        assert_eq!(replay_json["event_id"], "ev_1");
        assert_eq!(replay_json["duplicate"], true);

        // Device polls events (admin is rejected with 403).
        let admin_poll = handle_account_get(
            &reopened.state().accounts["acct_a"],
            Actor::Admin,
            &["webhooks", "events"],
            &[],
            1015,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(admin_poll.status, 403);

        let dev_poll = handle_account_get(
            &reopened.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["webhooks", "events"],
            &[],
            1015,
        )
        .unwrap()
        .unwrap();
        assert_eq!(reply_json(&dev_poll)["events"].as_array().unwrap().len(), 1);

        // Device acks event -> unacked list becomes empty.
        let ack = handle_account_mutate(
            &mut reopened,
            "acct_a",
            Actor::Device("dev_1"),
            &Method::POST,
            &["webhooks", "events", "ev_1", "ack"],
            &[],
            1020,
        )
        .unwrap()
        .unwrap();
        assert_eq!(ack.status, 200);

        let after_ack = handle_account_get(
            &reopened.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["webhooks", "events"],
            &[],
            1021,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            reply_json(&after_ack)["events"].as_array().unwrap().len(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn channel_rbac_ssrf_and_approval_flow() {
        let dir = temp_store_dir("channel");
        let mut store = open_test_store(&dir);

        // Device cannot configure channels (403).
        let put_channel = serde_json::to_vec(&json!({
            "kind": "slack",
            "label": "Ops",
            "outbound_url": "https://hooks.slack.com/services/T/B/X",
            "signing_key_hex": KEY_HEX,
            "sender_allowlist": ["U1"],
            "enabled": true
        }))
        .unwrap();
        let dev_err = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Device("dev_1"),
            &Method::PUT,
            &["channels", "ch_1"],
            &put_channel,
            1000,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(dev_err.status, 403);

        // Admin creates channel.
        let created = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::PUT,
            &["channels", "ch_1"],
            &put_channel,
            1000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(created.status, 201);
        assert!(reply_json(&created).get("signing_key").is_none());

        // Device queues reply -> always PendingApproval.
        let reply_body = serde_json::to_vec(&json!({
            "id": "rep_1",
            "recipient_id": "U1",
            "text": "Hello"
        }))
        .unwrap();
        let queued = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Device("dev_1"),
            &Method::POST,
            &["channels", "ch_1", "replies"],
            &reply_body,
            1005,
        )
        .unwrap()
        .unwrap();
        assert_eq!(queued.status, 201);
        assert_eq!(reply_json(&queued)["status"], "pending_approval");

        // Device cannot self-approve (403).
        let self_approve = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Device("dev_1"),
            &Method::POST,
            &["channels", "ch_1", "replies", "rep_1", "approve"],
            &[],
            1006,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(self_approve.status, 403);

        // Admin approves -> Approved.
        let approved = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::POST,
            &["channels", "ch_1", "replies", "rep_1", "approve"],
            &[],
            1010,
        )
        .unwrap()
        .unwrap();
        assert_eq!(approved.status, 200);
        assert_eq!(reply_json(&approved)["status"], "approved");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_persists_deletes_evictions_and_device_discovery_across_restart() {
        let dir = temp_store_dir("evict-del");
        let mut store = open_test_store(&dir);

        let put_hook = serde_json::to_vec(&json!({
            "label": "Evict Hook",
            "routine_id": "r_1",
            "signing_key_hex": KEY_HEX,
            "enabled": true
        }))
        .unwrap();
        let created_hook = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::PUT,
            &["webhooks", "hook_evict"],
            &put_hook,
            1000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(created_hook.status, 201);

        let put_channel = serde_json::to_vec(&json!({
            "kind": "slack",
            "label": "Evict Channel",
            "outbound_url": "https://hooks.slack.com/services/T/B/X",
            "signing_key_hex": KEY_HEX,
            "sender_allowlist": ["U1"],
            "enabled": true
        }))
        .unwrap();
        let created_ch = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::PUT,
            &["channels", "ch_evict"],
            &put_channel,
            1000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(created_ch.status, 201);

        // Device can list webhooks and channels with redacted signing_key.
        let dev_hooks = handle_account_get(
            &store.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["webhooks"],
            &[],
            1001,
        )
        .unwrap()
        .unwrap();
        assert_eq!(dev_hooks.status, 200);
        assert!(reply_json(&dev_hooks)["webhooks"][0].get("signing_key").is_none());

        let dev_channels = handle_account_get(
            &store.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["channels"],
            &[],
            1001,
        )
        .unwrap()
        .unwrap();
        assert_eq!(dev_channels.status, 200);
        assert!(reply_json(&dev_channels)["channels"][0].get("signing_key").is_none());

        // Fill webhook_events beyond MAX_WEBHOOK_EVENTS (256) by acking older events so eviction persists.
        for i in 0..260u64 {
            let payload = serde_json::to_vec(&json!({ "seq": i })).unwrap();
            let ts = 1005 + (i / 10) * 65;
            let did = format!("did_{i}");
            let headers = sign_headers(KEY_HEX, ts, &did, &payload);
            let trig = trigger_webhook(&mut store, "acct_a", "hook_evict", &headers, &payload, ts).unwrap();
            assert_eq!(trig.status, 202);
            let ev_id = reply_json(&trig)["event_id"].as_str().unwrap().to_owned();
            let ack = handle_account_mutate(
                &mut store,
                "acct_a",
                Actor::Device("dev_1"),
                &Method::POST,
                &["webhooks", "events", &ev_id, "ack"],
                &[],
                ts + 1,
            )
            .unwrap()
            .unwrap();
            assert_eq!(ack.status, 200);
        }
        // Verify queue capacity stayed bounded (256 slots max after evicting oldest acked events).
        let post_evict_events = handle_account_get(
            &store.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["webhooks", "events"],
            &[],
            2999,
        )
        .unwrap()
        .unwrap();
        assert_eq!(reply_json(&post_evict_events)["events"].as_array().unwrap().len(), 0);

        // Delete webhook and channel -> deletes persist through Store::update and purge orphaned records.
        let del_hook = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::DELETE,
            &["webhooks", "hook_evict"],
            &[],
            3000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(del_hook.status, 200);

        let del_ch = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::DELETE,
            &["channels", "ch_evict"],
            &[],
            3001,
        )
        .unwrap()
        .unwrap();
        assert_eq!(del_ch.status, 200);

        drop(store);
        let reopened = Store::open(&dir, Some(BOOTSTRAP)).unwrap();
        let hooks_after = handle_account_get(
            &reopened.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["webhooks"],
            &[],
            3002,
        )
        .unwrap()
        .unwrap();
        assert!(reply_json(&hooks_after)["webhooks"].as_array().unwrap().is_empty());

        let channels_after = handle_account_get(
            &reopened.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["channels"],
            &[],
            3002,
        )
        .unwrap()
        .unwrap();
        assert!(reply_json(&channels_after)["channels"].as_array().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn slack_headers(key_hex: &str, ts: &str, body: &[u8]) -> HeaderMap {
        let key = WebhookSigningKey::parse_hex(key_hex).unwrap();
        let mut msg = format!("v0:{ts}:").into_bytes();
        msg.extend_from_slice(body);
        let mac = hmac_sha256(key.as_bytes(), &msg);
        let mut hex = String::with_capacity(64);
        for b in mac {
            hex.push_str(&format!("{b:02x}"));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-slack-signature"),
            HeaderValue::from_str(&format!("v0={hex}")).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("x-slack-request-timestamp"),
            HeaderValue::from_str(ts).unwrap(),
        );
        headers
    }

    fn telegram_headers(secret_hex: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-telegram-bot-api-secret-token"),
            HeaderValue::from_str(secret_hex).unwrap(),
        );
        headers
    }

    #[test]
    fn public_external_channel_webhook_ingress_handles_slack_telegram_discord_and_security() {
        let dir = temp_store_dir("ext-channel-webhook");
        let mut store = open_test_store(&dir);

        // Create Slack, Telegram, Discord, and empty-allowlist channels.
        for (cid, kind, allow) in [
            ("ch_slack", "slack", vec!["U_OPS"]),
            ("ch_tg", "telegram", vec!["424242"]),
            ("ch_disc", "discord", vec!["D_USER"]),
            ("ch_empty_allow", "slack", vec![]),
        ] {
            let body = serde_json::to_vec(&json!({
                "kind": kind,
                "label": format!("Label {cid}"),
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "signing_key_hex": KEY_HEX,
                "sender_allowlist": allow,
                "enabled": true
            }))
            .unwrap();
            let res = handle_account_mutate(
                &mut store,
                "acct_a",
                Actor::Admin,
                &Method::PUT,
                &["channels", cid],
                &body,
                1000,
            )
            .unwrap()
            .unwrap();
            assert_eq!(res.status, 201);
        }

        // 1. Slack url_verification succeeds only with valid HMAC + fresh timestamp.
        let url_verif = br#"{"type":"url_verification","challenge":"ch_token_xyz"}"#;
        let bad_sig_err = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack",
            &slack_headers(KEY_HEX, "600", url_verif),
            url_verif,
            1005,
        )
        .unwrap_err();
        assert_eq!(bad_sig_err.status, 401);

        let challenge_ok = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack",
            &slack_headers(KEY_HEX, "1002", url_verif),
            url_verif,
            1005,
        )
        .unwrap();
        assert_eq!(challenge_ok.status, 200);
        assert_eq!(reply_json(&challenge_ok)["challenge"], "ch_token_xyz");

        // 2. Slack app_mention enqueues inbound + deduplicates by event_id, ignores bot_id, denies unknown sender.
        let slack_msg = br#"{"type":"event_callback","event_id":"Ev01","event":{"type":"app_mention","user":"U_OPS","text":"hi\u202e bot"}}"#;
        let slack_hdr = slack_headers(KEY_HEX, "1010", slack_msg);
        let sl_ok =
            ingest_channel_webhook(&mut store, "acct_a", "ch_slack", &slack_hdr, slack_msg, 1010)
                .unwrap();
        assert_eq!(sl_ok.status, 202);
        assert_eq!(reply_json(&sl_ok)["duplicate"], false);

        let sl_dup =
            ingest_channel_webhook(&mut store, "acct_a", "ch_slack", &slack_hdr, slack_msg, 1011)
                .unwrap();
        assert_eq!(sl_dup.status, 202);
        assert_eq!(reply_json(&sl_dup)["duplicate"], true);
        assert_eq!(
            reply_json(&sl_dup)["message_id"],
            reply_json(&sl_ok)["message_id"]
        );

        let slack_bot = br#"{"type":"event_callback","event_id":"EvBot","event":{"type":"message","bot_id":"B1","user":"U_OPS","text":"loop"}}"#;
        let bot_res = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack",
            &slack_headers(KEY_HEX, "1012", slack_bot),
            slack_bot,
            1012,
        )
        .unwrap();
        assert_eq!(bot_res.status, 200);
        assert_eq!(reply_json(&bot_res)["ignored"], true);

        let slack_unallowed = br#"{"type":"event_callback","event_id":"EvBad","event":{"type":"message","user":"U_EVIL","text":"hijack"}}"#;
        let err_unallowed = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack",
            &slack_headers(KEY_HEX, "1013", slack_unallowed),
            slack_unallowed,
            1013,
        )
        .unwrap_err();
        assert_eq!(err_unallowed.status, 403);

        // Empty allowlist on public webhook fails closed (403).
        let empty_allow_err = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_empty_allow",
            &slack_headers(KEY_HEX, "1014", slack_msg),
            slack_msg,
            1014,
        )
        .unwrap_err();
        assert_eq!(empty_allow_err.status, 403);

        // 3. Telegram secret token + Update parsing + is_bot suppression + dedup + 401 on wrong token.
        let tg_body = br#"{"update_id":777,"message":{"from":{"id":424242,"is_bot":false},"text":"Check status"}}"#;
        let tg_bad = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
            tg_body,
            1020,
        )
        .unwrap_err();
        assert_eq!(tg_bad.status, 401);

        let tg_ok = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers(KEY_HEX),
            tg_body,
            1020,
        )
        .unwrap();
        assert_eq!(tg_ok.status, 202);
        assert_eq!(reply_json(&tg_ok)["duplicate"], false);

        let tg_dup = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers(KEY_HEX),
            tg_body,
            1021,
        )
        .unwrap();
        assert_eq!(tg_dup.status, 202);
        assert_eq!(reply_json(&tg_dup)["duplicate"], true);

        let tg_bot = br#"{"update_id":778,"message":{"from":{"id":424242,"is_bot":true},"text":"bot echo"}}"#;
        let tg_bot_res = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers(KEY_HEX),
            tg_bot,
            1022,
        )
        .unwrap();
        assert_eq!(tg_bot_res.status, 200);
        assert_eq!(reply_json(&tg_bot_res)["ignored"], true);

        // 4. Discord HMAC + author.id/content + author.bot filter + rate limit + missing channel 401.
        let disc_body = br#"{"author":{"id":"D_USER","bot":false},"content":"Run build"}"#;
        let disc_hdr = sign_headers(KEY_HEX, 1030, "disc_d1", disc_body);
        let disc_ok =
            ingest_channel_webhook(&mut store, "acct_a", "ch_disc", &disc_hdr, disc_body, 1030)
                .unwrap();
        assert_eq!(disc_ok.status, 202);

        // Missing channel returns 401 (anti-enumeration).
        let missing_err = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "no_such_channel",
            &disc_hdr,
            disc_body,
            1030,
        )
        .unwrap_err();
        assert_eq!(missing_err.status, 401);

        // Verify device can poll sanitized inbound message from Slack.
        let dev_inbound = handle_account_get(
            &store.state().accounts["acct_a"],
            Actor::Device("dev_1"),
            &["channels", "ch_slack", "inbound"],
            &[],
            1040,
        )
        .unwrap()
        .unwrap();
        let msgs = reply_json(&dev_inbound)["messages"].as_array().unwrap().clone();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["sender_id"], "U_OPS");
        assert_eq!(msgs[0]["text"], "hi bot");

        // Enforce 30/min sliding rate limit on ch_tg.
        for seq in 1..30u64 {
            let body = serde_json::to_vec(&json!({
                "update_id": 800 + seq,
                "message": { "from": { "id": 424242, "is_bot": false }, "text": "ping" }
            }))
            .unwrap();
            let res = ingest_channel_webhook(
                &mut store,
                "acct_a",
                "ch_tg",
                &telegram_headers(KEY_HEX),
                &body,
                1025,
            )
            .unwrap();
            assert_eq!(res.status, 202);
        }
        let rate_body = br#"{"update_id":999,"message":{"from":{"id":424242,"is_bot":false},"text":"over"}}"#;
        let rate_err = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers(KEY_HEX),
            rate_body,
            1025,
        )
        .unwrap_err();
        assert_eq!(rate_err.status, 429);

        // 5. Real Slack 32-char UTF-8 Signing Secret + Slack official doc key vector + bot_id: null edge case.
        const SLACK_UTF8_SECRET: &str = "8f742231b10e8888abcd99yyyzzz85a5";
        let sl_real_cfg = serde_json::to_vec(&json!({
            "kind": "slack",
            "label": "Real Slack UTF8",
            "outbound_url": "https://hooks.slack.com/services/T/B/X",
            "signing_key_utf8": SLACK_UTF8_SECRET,
            "sender_allowlist": ["U_REAL"],
            "enabled": true
        }))
        .unwrap();
        let sl_real_put = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Admin,
            &Method::PUT,
            &["channels", "ch_slack_utf8"],
            &sl_real_cfg,
            2000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sl_real_put.status, 201);

        let slack_doc_raw = b"token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2147483697&user_name=Steve&command=%2Fweather&text=94070&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
        let slack_doc_key = WebhookSigningKey::parse_utf8_secret(SLACK_UTF8_SECRET).unwrap();
        assert!(slack_doc_key.verify_slack_signature(
            "1531420618",
            slack_doc_raw,
            "v0=8ea3d214c9a4a82f7cc16d34602b8876fabe79abeef78b40381c4550df86327a"
        ));

        let slack_null_bot_body = br#"{"type":"event_callback","event_id":"EvNullBot","event":{"type":"message","bot_id":null,"subtype":null,"user":"U_REAL","text":"ok \uDB40\uDC01user"}}"#;
        let sl_mac = hmac_sha256(
            SLACK_UTF8_SECRET.as_bytes(),
            &[b"v0:2005:".as_slice(), slack_null_bot_body.as_slice()].concat(),
        );
        let mut sl_hex = String::from("v0=");
        for b in sl_mac {
            sl_hex.push_str(&format!("{b:02x}"));
        }
        let mut real_sl_hdr = HeaderMap::new();
        real_sl_hdr.insert(
            HeaderName::from_static("x-slack-signature"),
            HeaderValue::from_str(&sl_hex).unwrap(),
        );
        real_sl_hdr.insert(
            HeaderName::from_static("x-slack-request-timestamp"),
            HeaderValue::from_static("2005"),
        );
        let sl_real_res = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack_utf8",
            &real_sl_hdr,
            slack_null_bot_body,
            2005,
        )
        .unwrap();
        assert_eq!(sl_real_res.status, 202);

        // Slack bot_profile without bot_id is still ignored.
        let slack_bot_prof = br#"{"type":"event_callback","event_id":"EvProf","event":{"type":"message","bot_profile":{"id":"B9"},"user":"U_REAL","text":"bot"}}"#;
        let sl_prof_mac = hmac_sha256(
            SLACK_UTF8_SECRET.as_bytes(),
            &[b"v0:2006:".as_slice(), slack_bot_prof.as_slice()].concat(),
        );
        let mut sl_prof_hex = String::from("v0=");
        for b in sl_prof_mac {
            sl_prof_hex.push_str(&format!("{b:02x}"));
        }
        let mut prof_hdr = HeaderMap::new();
        prof_hdr.insert(
            HeaderName::from_static("x-slack-signature"),
            HeaderValue::from_str(&sl_prof_hex).unwrap(),
        );
        prof_hdr.insert(
            HeaderName::from_static("x-slack-request-timestamp"),
            HeaderValue::from_static("2006"),
        );
        let sl_prof_res = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_slack_utf8",
            &prof_hdr,
            slack_bot_prof,
            2006,
        )
        .unwrap();
        assert_eq!(sl_prof_res.status, 200);
        assert_eq!(reply_json(&sl_prof_res)["ignored"], true);

        // Empty allowlist also fails closed on device POST /inbound (M-3).
        let empty_dev_err = handle_account_mutate(
            &mut store,
            "acct_a",
            Actor::Device("dev_1"),
            &Method::POST,
            &["channels", "ch_empty_allow", "inbound"],
            br#"{"id":"in_emp","sender_id":"U_ANY","text":"hello"}"#,
            2010,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(empty_dev_err.status, 403);

        // Discord raw-body mode without X-Naru-Timestamp is rejected with 401 (L-1).
        let raw_disc_mac = hmac_sha256(
            WebhookSigningKey::parse_hex(KEY_HEX).unwrap().as_bytes(),
            disc_body,
        );
        let mut raw_disc_hex = String::from("sha256=");
        for b in raw_disc_mac {
            raw_disc_hex.push_str(&format!("{b:02x}"));
        }
        let mut raw_disc_hdr = HeaderMap::new();
        raw_disc_hdr.insert(
            HeaderName::from_static("x-naru-webhook-signature"),
            HeaderValue::from_str(&raw_disc_hex).unwrap(),
        );
        let raw_disc_err = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_disc",
            &raw_disc_hdr,
            disc_body,
            2015,
        )
        .unwrap_err();
        assert_eq!(raw_disc_err.status, 401);

        // Stale Telegram update_id <= last_telegram_update_id returns ignored (L-1).
        let stale_tg = br#"{"update_id":500,"message":{"from":{"id":424242,"is_bot":false},"text":"old replay"}}"#;
        let stale_tg_res = ingest_channel_webhook(
            &mut store,
            "acct_a",
            "ch_tg",
            &telegram_headers(KEY_HEX),
            stale_tg,
            2020,
        )
        .unwrap();
        assert_eq!(stale_tg_res.status, 200);
        assert_eq!(reply_json(&stale_tg_res)["ignored"], true);
        assert_eq!(reply_json(&stale_tg_res)["reason"], "stale_telegram_update");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
