//! Transport for the fixed beta surfaces of the Naru device service.
#[cfg(windows)]
mod auto_sync;
#[cfg(windows)]
pub use auto_sync::auto_sync;
mod changes;
pub mod channels_client;
#[cfg(windows)]
pub(crate) mod credential;
pub(crate) mod copy_wire;
mod merkle;
pub mod remote_executor;
pub mod remote_host;
pub mod vault_sync_client;

use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    redirect::Policy,
    Method,
};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};

const MAX_BODY: usize = 64 * 1024;
const MAX_VALUE: usize = 48 * 1024;
const MAX_REQUEST: usize = MAX_BODY + 8 * 1024;
const MAX_RESPONSE: usize = 256 * 1024;
const MAX_CHANGES_RESPONSE: usize = MAX_RESPONSE + 1024;
const INVALID: &str = "나루 기기 서비스 요청을 확인하세요.";
const ENDPOINT: &str = "HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.";
const TOKEN: &str = "나루 서버 토큰을 확인하세요.";
const CONNECTION: &str = "나루 서버에 연결하지 못했습니다. 서버 주소와 연결 상태를 확인하세요.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(rename = "type")]
    kind: String,
    endpoint: String,
    account_id: String,
    token: String,
    operation: String,
    #[serde(default, deserialize_with = "present_id")]
    object_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present_id")]
    command_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    body: Option<Value>,
}

fn present<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(de).map(Some)
}

fn present_id<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

#[derive(Clone, Copy)]
enum Actor {
    // A bare 32-byte secret. Its authority (admin, bootstrap or recovery) is checked by the server.
    Admin,
    Device,
    Either,
}

struct Route {
    method: Method,
    path: String,
    actor: Actor,
    response: Response,
}

#[derive(Clone)]
enum Response {
    Raw,
    Changes { after: u64 },
    ShortcutChangeMetadata,
    MerkleNode { prefix: String },
    MerkleLeaves { prefix: String },
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// A saved tab group transfer ID: 3..=40 of `a-z0-9-`, not starting or ending with a dash.
fn valid_transfer_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (3..=40).contains(&bytes.len())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase() || *byte == b'-')
        && bytes.first() != Some(&b'-')
        && bytes.last() != Some(&b'-')
}

pub(crate) fn endpoint(raw: &str) -> Result<Url, String> {
    let (_, origin) = raw.split_once("://").ok_or(ENDPOINT)?;
    let authority = origin.strip_suffix('/').unwrap_or(origin);
    if authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ENDPOINT.into());
    }
    let url = Url::parse(raw).map_err(|_| ENDPOINT)?;
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => return Err(ENDPOINT.into()),
    };
    if !(url.scheme() == "https" || local && url.scheme() == "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(ENDPOINT.into());
    }
    Ok(url)
}

pub(crate) fn valid_secret(secret: &str) -> bool {
    secret.len() == 43
        && URL_SAFE_NO_PAD
            .decode_slice(secret, &mut [0; 32])
            .is_ok_and(|size| size == 32)
}

fn bearer(token: &str, actor: Actor) -> Result<HeaderValue, String> {
    let valid = match token.split_once('.') {
        Some((id, secret)) => {
            !matches!(actor, Actor::Admin) && valid_id(id) && valid_secret(secret)
        }
        None => !matches!(actor, Actor::Device) && valid_secret(token),
    };
    if !valid {
        return Err(TOKEN.into());
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| TOKEN)?;
    header.set_sensitive(true);
    Ok(header)
}

#[cfg(windows)]
pub(crate) fn valid_device_token(token: &str) -> bool {
    bearer(token, Actor::Device).is_ok()
}

fn bounded_value(value: &Value) -> bool {
    fn within_depth(value: &Value, remaining: usize) -> bool {
        remaining != 0
            && match value {
                Value::Array(items) => items.iter().all(|item| within_depth(item, remaining - 1)),
                Value::Object(items) => {
                    items.values().all(|item| within_depth(item, remaining - 1))
                }
                _ => true,
            }
    }
    within_depth(value, 64) && serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_VALUE)
}

pub(crate) fn fields(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)))
}

fn valid_link(link: &str) -> bool {
    if link.encode_utf16().count() > 4096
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
        && Url::parse(link).is_ok_and(|url| {
            url.has_host() && url.username().is_empty() && url.password().is_none()
        })
}

fn valid_payload(payload: &Value) -> bool {
    match payload["kind"].as_str() {
        Some("device_info") => fields(payload, &["kind"]),
        Some("count_text") => {
            fields(payload, &["kind", "text"])
                && payload["text"]
                    .as_str()
                    .is_some_and(|text| text.encode_utf16().count() <= 4096)
        }
        Some("share_link") => {
            fields(payload, &["kind", "url"]) && payload["url"].as_str().is_some_and(valid_link)
        }
        Some("open_url") => {
            (fields(payload, &["kind", "url"])
                || (fields(payload, &["kind", "url", "profile_id"])
                    && (payload["profile_id"].is_null()
                        || payload["profile_id"].as_str().is_some_and(valid_id))))
                && payload["url"].as_str().is_some_and(valid_link)
        }
        _ => false,
    }
}

fn valid_task_result(result: &Value) -> bool {
    match (result["outcome"].as_str(), result["kind"].as_str()) {
        (Some("rejected"), None) => {
            fields(result, &["outcome", "reason"])
                && matches!(result["reason"].as_str(), Some("user" | "unsupported"))
        }
        (Some("completed"), Some("share_link" | "open_url")) => {
            fields(result, &["outcome", "kind"])
        }
        (Some("completed"), Some("count_text")) => {
            fields(result, &["outcome", "kind", "count"])
                && result["count"].as_u64().is_some_and(|count| count <= 4096)
        }
        (Some("completed"), Some("device_info")) => {
            fields(result, &["outcome", "kind", "version", "capabilities"])
                && result["version"].as_str().is_some_and(|version| {
                    !version.trim().is_empty() && version.encode_utf16().count() <= 80
                })
                && result["capabilities"].as_array().is_some_and(|kinds| {
                    kinds.len() <= 4
                        && kinds.iter().all(|kind| {
                            matches!(
                                kind.as_str(),
                                Some("device_info" | "count_text" | "share_link" | "open_url")
                            )
                        })
                })
        }
        _ => false,
    }
}

fn valid_share(body: &Value) -> bool {
    if !fields(body, &["id", "share_secret", "ttl_seconds", "title", "messages"])
        || !body["id"].as_str().is_some_and(valid_id)
        || !body["share_secret"].as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        || !body["ttl_seconds"].as_u64().is_some_and(|n| (60..=2_592_000).contains(&n))
        || !body["title"].as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 120 && !s.chars().any(char::is_control))
    {
        return false;
    }
    let Some(messages) = body["messages"].as_array() else { return false };
    if !(1..=100).contains(&messages.len()) {
        return false;
    }
    let mut total = 0;
    for message in messages {
        let Some(text) = message["text"].as_str() else { return false };
        if !fields(message, &["role", "text"])
            || !matches!(message["role"].as_str(), Some("user" | "assistant"))
            || text.trim().is_empty() || text.len() > 8192
            || text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return false;
        }
        total += text.len();
    }
    total <= 32_768
}

fn valid_channel_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= crate::channels::MAX_LABEL_CHARS
        && !label
            .chars()
            .any(|ch| ch.is_control() || crate::channels::is_bidi_or_format_char(ch))
}

fn valid_channel_sender(sender: &str) -> bool {
    let trimmed = sender.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= crate::channels::MAX_SENDER_ID_CHARS
        && !sender
            .chars()
            .any(|ch| ch.is_control() || crate::channels::is_bidi_or_format_char(ch))
}

fn valid_channel_text(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && text.len() <= crate::channels::MAX_REPLY_TEXT_BYTES
        && !text.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\t'))
                || crate::channels::is_bidi_or_format_char(ch)
        })
}

fn valid_webhook_upsert_body(body: &Value) -> bool {
    fields(body, &["label", "routine_id", "signing_key_hex", "enabled"])
        && body["label"].as_str().is_some_and(valid_channel_label)
        && body["routine_id"].as_str().is_some_and(valid_id)
        && body["signing_key_hex"]
            .as_str()
            .is_some_and(channels_client::valid_signing_key_hex)
        && body["enabled"].is_boolean()
}

fn valid_channel_upsert_body(body: &Value) -> bool {
    let Some(map) = body.as_object() else {
        return false;
    };
    const ALLOWED_KEYS: &[&str] = &[
        "kind",
        "label",
        "outbound_url",
        "signing_key_hex",
        "sender_allowlist",
        "enabled",
    ];
    if !map.keys().all(|k| ALLOWED_KEYS.contains(&k.as_str())) {
        return false;
    }
    if !matches!(
        map.get("kind").and_then(Value::as_str),
        Some("slack" | "discord" | "telegram" | "generic_webhook")
    ) {
        return false;
    }
    if !map
        .get("label")
        .and_then(Value::as_str)
        .is_some_and(valid_channel_label)
    {
        return false;
    }
    if !map
        .get("signing_key_hex")
        .and_then(Value::as_str)
        .is_some_and(channels_client::valid_signing_key_hex)
    {
        return false;
    }
    if !map.get("enabled").is_some_and(Value::is_boolean) {
        return false;
    }
    if let Some(url_val) = map.get("outbound_url") {
        if !url_val.is_null()
            && !url_val
                .as_str()
                .is_some_and(|u| crate::channels::validate_public_https_url(u).is_ok())
        {
            return false;
        }
    }
    if let Some(allow_val) = map.get("sender_allowlist") {
        let Some(items) = allow_val.as_array() else {
            return false;
        };
        if items.len() > crate::channels::MAX_SENDER_ALLOWLIST
            || !items
                .iter()
                .all(|item| item.as_str().is_some_and(valid_channel_sender))
        {
            return false;
        }
    }
    true
}

fn route(surface: &str, input: &Input) -> Result<Route, String> {
    if input.kind != "naru_device_request" || !valid_id(&input.account_id) {
        return Err(INVALID.into());
    }
    let object = input.object_id.as_ref().and_then(|id| id.as_deref());
    let command = input.command_id.as_ref().and_then(|id| id.as_deref());
    if object.is_some_and(|id| !valid_id(id)) || command.is_some_and(|id| !valid_id(id)) {
        return Err(INVALID.into());
    }
    let body = input.body.as_ref();
    let (method, path, actor) = match (surface, input.operation.as_str(), object, command, body) {
        ("cloud-sync", "object_changes", None, None, Some(body))
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            return Ok(Route {
                method: Method::GET,
                path: format!("/v1/accounts/{}/changes", input.account_id),
                actor: Actor::Device,
                response: Response::Changes {
                    after: changes::after(body).ok_or(INVALID)?,
                },
            });
        }
        ("cloud-sync", "shortcut_change_metadata", None, None, None)
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            return Ok(Route {
                method: Method::GET,
                path: format!("/v1/accounts/{}/newtab-shortcuts", input.account_id),
                actor: Actor::Device,
                response: Response::ShortcutChangeMetadata,
            });
        }
        ("cloud-sync", "merkle_root", None, None, None)
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            return Ok(Route {
                method: Method::GET,
                path: format!("/v1/accounts/{}/merkle", input.account_id),
                actor: Actor::Device,
                response: Response::MerkleNode {
                    prefix: String::new(),
                },
            });
        }
        ("cloud-sync", "merkle_node", Some(prefix), None, None)
            if input.command_id.is_none() && merkle::valid_node_prefix(prefix) =>
        {
            return Ok(Route {
                method: Method::GET,
                path: format!("/v1/accounts/{}/merkle/{prefix}", input.account_id),
                actor: Actor::Device,
                response: Response::MerkleNode {
                    prefix: prefix.to_owned(),
                },
            });
        }
        ("cloud-sync", "merkle_leaves", Some(prefix), None, None)
            if input.command_id.is_none() && merkle::valid_leaf_prefix(prefix) =>
        {
            return Ok(Route {
                method: Method::GET,
                path: format!("/v1/accounts/{}/merkle/{prefix}", input.account_id),
                actor: Actor::Device,
                response: Response::MerkleLeaves {
                    prefix: prefix.to_owned(),
                },
            });
        }
        ("conversation-share", "share_create", None, None, Some(body)) if valid_share(body) => {
            (Method::POST, "shares".into(), Actor::Either)
        }
        ("conversation-share", "share_list", None, None, None) => {
            (Method::GET, "shares".into(), Actor::Either)
        }
        ("conversation-share", "share_revoke", Some(id), None, None) => {
            (Method::DELETE, format!("shares/{id}"), Actor::Either)
        }
        ("cloud-sync", "memory_copies_list", after, None, None)
            if input.command_id.is_none()
                && (input.object_id.is_none() || after.is_some_and(crate::memory::valid_copy_id)) =>
        {
            let path = after.map_or_else(|| "memory-copies".into(), |id| format!("memory-copies/after/{id}"));
            (Method::GET, path, Actor::Device)
        }
        ("cloud-sync", "memory_copy_get", Some(id), None, None)
            if input.command_id.is_none() && crate::memory::valid_copy_id(id) =>
        {
            (Method::GET, format!("memory-copies/{id}"), Actor::Device)
        }
        ("cloud-sync", "memory_copy_put", Some(id), None, Some(body))
            if input.command_id.is_none()
                && crate::memory::valid_copy_id(id)
                && fields(body, &["expected_version", "text"])
                && body["expected_version"].is_u64()
                && body["text"].as_str().is_some_and(crate::memory::valid_copy_text) =>
        {
            (Method::PUT, format!("memory-copies/{id}"), Actor::Device)
        }
        ("cloud-sync", "memory_copy_delete", Some(id), None, Some(body))
            if input.command_id.is_none()
                && crate::memory::valid_copy_id(id)
                && fields(body, &["expected_version"])
                && body["expected_version"].as_u64().is_some_and(|v| v > 0) =>
        {
            (Method::DELETE, format!("memory-copies/{id}"), Actor::Device)
        }
        ("cloud-sync", "shortcuts_get", None, None, None) => {
            (Method::GET, "newtab-shortcuts".into(), Actor::Device)
        }
        ("cloud-sync", "shortcuts_put", None, None, Some(body))
            if fields(body, &["expected_version", "value"])
                && body["expected_version"].is_u64()
                && fields(&body["value"], &["kind", "links"])
                && body["value"]["kind"] == "naru_newtab_shortcuts_v1"
                && body["value"]["links"].as_array().is_some_and(|links| (1..=12).contains(&links.len()))
                && bounded_value(&body["value"]) =>
        {
            (Method::PUT, "newtab-shortcuts".into(), Actor::Device)
        }
        ("cloud-sync", "shortcuts_delete", None, None, Some(body))
            if fields(body, &["expected_version"])
                && body["expected_version"].as_u64().is_some_and(|version| version > 0) =>
        {
            (Method::DELETE, "newtab-shortcuts".into(), Actor::Device)
        }
        ("cloud-sync", "object_get", Some(id), None, None) => {
            (Method::GET, format!("objects/{id}"), Actor::Device)
        }
        ("cloud-sync", "object_put", Some(id), None, Some(body))
            if fields(body, &["expected_version", "value"])
                && body["expected_version"].is_u64()
                && bounded_value(&body["value"]) =>
        {
            (Method::PUT, format!("objects/{id}"), Actor::Device)
        }
        ("cloud-sync", "bookmark_copies_list", after, None, None) => (
            Method::GET,
            after.map_or("bookmark-copies".into(), |id| format!("bookmark-copies/after/{id}")),
            Actor::Device,
        ),
        // Saved tab group discovery: a fixed device-only list whose cursor is a transfer ID.
        ("cloud-sync", "tab_group_copies_list", after, None, None)
            if after.is_none_or(valid_transfer_id) =>
        {
            (
                Method::GET,
                after.map_or("tab-group-copies".into(), |id| format!("tab-group-copies/after/{id}")),
                Actor::Device,
            )
        }
        // A zero version would make the server record a tombstone for an object that never existed.
        ("cloud-sync", "object_delete", Some(id), None, Some(body))
            if fields(body, &["expected_version"])
                && body["expected_version"].as_u64().is_some_and(|version| version > 0) =>
        {
            (Method::DELETE, format!("objects/{id}"), Actor::Device)
        }
        ("remote-tasks" | "device-management", "device_list", None, None, None) => {
            (Method::GET, "devices".into(), Actor::Admin)
        }
        ("device-management", "recovery_key_status", None, None, None) => {
            (Method::GET, "recovery-key".into(), Actor::Admin)
        }
        ("device-management", "recovery_key_set", None, None, Some(body))
            if fields(body, &["expected_version", "recovery_secret"])
                && body["expected_version"].as_u64().is_some()
                && body["recovery_secret"].as_str().is_some_and(valid_secret) =>
        {
            (Method::PUT, "recovery-key".into(), Actor::Admin)
        }
        ("device-management", "account_recover", None, None, Some(body))
            if fields(body, &["admin_secret"])
                && body["admin_secret"].as_str().is_some_and(valid_secret) =>
        {
            // The server authenticates the recovery key on this route.
            (Method::POST, "recover".into(), Actor::Admin)
        }
        ("device-management", "account_create", None, None, Some(body))
            if fields(body, &["account_id", "admin_secret"])
                && body["account_id"].as_str() == Some(input.account_id.as_str())
                && body["admin_secret"].as_str().is_some_and(valid_secret) =>
        {
            // The server authenticates its bootstrap secret on this collection route.
            return Ok(Route {
                method: Method::POST,
                path: "/v1/accounts".into(),
                actor: Actor::Admin,
                response: Response::Raw,
            });
        }
        ("device-management", "device_register", Some(id), None, Some(body))
            if fields(body, &["label", "device_secret"])
                && body["label"].as_str().is_some_and(|label| {
                    !label.trim().is_empty() && label.len() <= 80 && !label.chars().any(char::is_control)
                })
                && body["device_secret"].as_str().is_some_and(valid_secret) =>
        {
            (Method::PUT, format!("devices/{id}"), Actor::Admin)
        }
        // Owner-only: one named device, no body, administrator secret. No command routes here.
        ("device-management", "device_revoke", Some(id), None, None) => {
            (Method::DELETE, format!("devices/{id}"), Actor::Admin)
        }
        ("remote-tasks", "command_enqueue", None, Some(id), Some(body))
            if fields(body, &["target", "payload"])
                && body["target"].as_str().is_some_and(valid_id)
                && valid_payload(&body["payload"]) =>
        {
            (Method::PUT, format!("commands/{id}"), Actor::Admin)
        }
        ("remote-tasks", "command_claim", None, None, Some(body))
            if fields(body, &["claim_id"]) && body["claim_id"].as_str().is_some_and(valid_id) =>
        {
            (Method::POST, "commands/claim".into(), Actor::Device)
        }
        ("remote-tasks", "command_complete", None, Some(id), Some(body))
            if fields(body, &["claim_id", "result"])
                && body["claim_id"].as_str().is_some_and(valid_id)
                && valid_task_result(&body["result"]) =>
        {
            (Method::POST, format!("commands/{id}/result"), Actor::Device)
        }
        ("remote-tasks", "command_get", None, Some(id), None) => {
            (Method::GET, format!("commands/{id}"), Actor::Either)
        }
        ("remote-tasks", "command_cancel", None, Some(id), None) => {
            (Method::POST, format!("commands/{id}/cancel"), Actor::Admin)
        }
        ("channels", "webhooks_list", None, None, None)
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            (Method::GET, "webhooks".into(), Actor::Either)
        }
        ("channels", "webhook_upsert", Some(hook_id), None, Some(body))
            if input.command_id.is_none() && valid_webhook_upsert_body(body) =>
        {
            (Method::PUT, format!("webhooks/{hook_id}"), Actor::Admin)
        }
        ("channels", "webhook_delete", Some(hook_id), None, None)
            if input.command_id.is_none() =>
        {
            (Method::DELETE, format!("webhooks/{hook_id}"), Actor::Admin)
        }
        ("channels", "webhook_events_list", None, None, None)
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            (Method::GET, "webhooks/events".into(), Actor::Device)
        }
        ("channels", "webhook_event_ack", Some(event_id), None, None)
            if input.command_id.is_none() =>
        {
            (
                Method::POST,
                format!("webhooks/events/{event_id}/ack"),
                Actor::Device,
            )
        }
        ("channels", "channels_list", None, None, None)
            if input.object_id.is_none() && input.command_id.is_none() =>
        {
            (Method::GET, "channels".into(), Actor::Either)
        }
        ("channels", "channel_upsert", Some(channel_id), None, Some(body))
            if input.command_id.is_none() && valid_channel_upsert_body(body) =>
        {
            (Method::PUT, format!("channels/{channel_id}"), Actor::Admin)
        }
        ("channels", "channel_delete", Some(channel_id), None, None)
            if input.command_id.is_none() =>
        {
            (
                Method::DELETE,
                format!("channels/{channel_id}"),
                Actor::Admin,
            )
        }
        ("channels", "channel_inbound_list", Some(channel_id), None, None)
            if input.command_id.is_none() =>
        {
            (
                Method::GET,
                format!("channels/{channel_id}/inbound"),
                Actor::Device,
            )
        }
        ("channels", "channel_inbound_enqueue", Some(channel_id), None, Some(body))
            if input.command_id.is_none()
                && fields(body, &["id", "sender_id", "text"])
                && body["id"].as_str().is_some_and(valid_id)
                && body["sender_id"].as_str().is_some_and(valid_channel_sender)
                && body["text"].as_str().is_some_and(valid_channel_text) =>
        {
            (
                Method::POST,
                format!("channels/{channel_id}/inbound"),
                Actor::Device,
            )
        }
        ("channels", "channel_inbound_ack", Some(channel_id), Some(msg_id), None) => (
            Method::POST,
            format!("channels/{channel_id}/inbound/{msg_id}/ack"),
            Actor::Device,
        ),
        ("channels", "channel_replies_list", Some(channel_id), None, None)
            if input.command_id.is_none() =>
        {
            (
                Method::GET,
                format!("channels/{channel_id}/replies"),
                Actor::Either,
            )
        }
        ("channels", "channel_reply_create", Some(channel_id), None, Some(body))
            if input.command_id.is_none()
                && fields(body, &["id", "recipient_id", "text"])
                && body["id"].as_str().is_some_and(valid_id)
                && body["recipient_id"]
                    .as_str()
                    .is_some_and(valid_channel_sender)
                && body["text"].as_str().is_some_and(valid_channel_text) =>
        {
            (
                Method::POST,
                format!("channels/{channel_id}/replies"),
                Actor::Device,
            )
        }
        ("channels", "channel_reply_approve", Some(channel_id), Some(reply_id), None) => (
            Method::POST,
            format!("channels/{channel_id}/replies/{reply_id}/approve"),
            Actor::Admin,
        ),
        ("channels", "channel_reply_cancel", Some(channel_id), Some(reply_id), None) => (
            Method::POST,
            format!("channels/{channel_id}/replies/{reply_id}/cancel"),
            Actor::Admin,
        ),
        ("channels", "channel_reply_sent", Some(channel_id), Some(reply_id), None) => (
            Method::POST,
            format!("channels/{channel_id}/replies/{reply_id}/sent"),
            Actor::Device,
        ),
        _ => return Err(INVALID.into()),
    };
    let path = format!("/v1/accounts/{}/{}", input.account_id, path);
    Ok(Route {
        method,
        path,
        actor,
        response: Response::Raw,
    })
}

#[cfg(windows)]
pub fn saved_sync(profile: &std::path::Path, body: &[u8]) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "type")]
        kind: String,
    }

    if body.len() > MAX_REQUEST {
        return Err(INVALID.into());
    }
    let envelope: Envelope = serde_json::from_slice(body).map_err(|_| INVALID)?;
    match envelope.kind.as_str() {
        "naru_sync_credential" => credential::manage(profile, body),
        "naru_device_request" => request_with(body, "cloud-sync", |input, actor| {
            let token = credential::resolve(profile, &input.endpoint, &input.account_id, &input.token)?;
            bearer(&token, actor)
        }),
        _ => Err(INVALID.into()),
    }
}

pub fn request(body: &[u8], surface: &str) -> Result<Value, String> {
    request_with(body, surface, |input, actor| bearer(&input.token, actor))
}

/// Alias entrypoint for surface-scoped device-service requests (including `"channels"`).
pub fn handle_request(body: &[u8], surface: &str) -> Result<Value, String> {
    request(body, surface)
}

/// Validates a remote command payload and optional helper binary Authenticode signature
/// before handing the claimed command to the approval-gated executor.
pub fn verify_remote_execution_hook(
    raw_payload: &Value,
    helper_binary: Option<(&std::path::Path, crate::integrity::SignaturePolicy<'_>)>,
) -> Result<remote_executor::RemoteCommandPayload, String> {
    let payload: remote_executor::RemoteCommandPayload =
        serde_json::from_value(raw_payload.clone()).map_err(|_| INVALID.to_owned())?;
    payload.validate().map_err(|_| INVALID.to_owned())?;
    #[cfg(windows)]
    if let Some((path, policy)) = helper_binary {
        crate::integrity::authenticode::check_binary_with_policy(path, policy)
            .map_err(|_| "원격 명령 실행기의 서명 무결성을 확인하지 못했습니다.".to_owned())?;
    }
    #[cfg(not(windows))]
    let _ = helper_binary;
    Ok(payload)
}

fn request_with(
    body: &[u8],
    surface: &str,
    authorization: impl FnOnce(&Input, Actor) -> Result<HeaderValue, String>,
) -> Result<Value, String> {
    if body.len() > MAX_REQUEST {
        return Err(INVALID.into());
    }
    let input: Input = serde_json::from_slice(body).map_err(|_| INVALID)?;
    request_input(&input, surface, authorization)
}

fn request_input(
    input: &Input,
    surface: &str,
    authorization: impl FnOnce(&Input, Actor) -> Result<HeaderValue, String>,
) -> Result<Value, String> {
    let route = route(surface, input)?;
    let mut url = endpoint(&input.endpoint)?;
    let auth = authorization(input, route.actor)?;
    url.set_path(&route.path);
    let bytes = if let Response::Changes { after } = route.response {
        url.query_pairs_mut()
            .append_pair("after", &after.to_string())
            .append_pair("limit", &changes::PAGE_LIMIT.to_string());
        None
    } else {
        input.body.as_ref().map(serde_json::to_vec).transpose().map_err(|_| INVALID)?
    };
    if bytes.as_ref().is_some_and(|body| body.len() > MAX_BODY) {
        return Err(INVALID.into());
    }

    let mut builder = Client::builder()
        .no_proxy()
        // A request never forwards its device credentials to another origin.
        .redirect(Policy::none())
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10));
    if url.host_str() == Some("localhost") {
        // localhost must stay local even if the host resolver is overridden.
        let port = url.port_or_known_default().ok_or(ENDPOINT)?;
        builder = builder.resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    let client = builder.build().map_err(|_| CONNECTION)?;
    let mut request = client
        .request(route.method, url)
        .header(AUTHORIZATION, auth);
    if let Some(bytes) = bytes {
        request = request.header(CONTENT_TYPE, "application/json").body(bytes);
    }
    let response = request.send().map_err(|_| CONNECTION)?;
    let status = response.status().as_u16();
    if status == 204
        && !matches!(
            route.response,
            Response::ShortcutChangeMetadata
                | Response::MerkleNode { .. }
                | Response::MerkleLeaves { .. }
        )
    {
        return Ok(json!({ "ok": true, "status": status, "body": null }));
    }
    let response_limit = if matches!(route.response, Response::Changes { .. }) {
        MAX_CHANGES_RESPONSE
    } else {
        MAX_RESPONSE
    };
    if response
        .content_length()
        .is_some_and(|size| size > response_limit as u64)
    {
        return Err(CONNECTION.into());
    }
    let mut bytes = Vec::new();
    response
        .take((response_limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| CONNECTION)?;
    if bytes.len() > response_limit {
        return Err(CONNECTION.into());
    }
    let body = match route.response {
        Response::Changes { after } => changes::project(status, after, &bytes).ok_or(CONNECTION)?,
        Response::ShortcutChangeMetadata => {
            project_shortcut_metadata(status, &bytes).ok_or(CONNECTION)?
        }
        Response::MerkleNode { prefix } => {
            merkle::project_node(status, &prefix, &bytes).ok_or(CONNECTION)?
        }
        Response::MerkleLeaves { prefix } => {
            merkle::project_leaves(status, &prefix, &bytes).ok_or(CONNECTION)?
        }
        Response::Raw => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    };
    Ok(json!({ "ok": true, "status": status, "body": body }))
}

fn project_shortcut_metadata(status: u16, bytes: &[u8]) -> Option<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Copy {
        id: String,
        version: u64,
        deleted: bool,
        value: Value,
    }

    if status != 200 {
        return (!(200..300).contains(&status)).then_some(Value::Null);
    }
    let copy: Copy = serde_json::from_slice(bytes).ok()?;
    if copy.id != copy_wire::SHORTCUTS_ID || copy.version > 9_007_199_254_740_991 {
        return None;
    }
    let valid_value = match (copy.version, copy.deleted) {
        (0, false) | (1.., true) => copy.value.is_null(),
        (0, true) => false,
        (1.., false) => copy_wire::valid_shortcuts_value(&copy.value, false),
    };
    valid_value.then(|| {
        json!({
            "id": copy.id,
            "version": copy.version,
            "deleted": copy.deleted,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    const ADMIN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn input(op: &str) -> Value {
        json!({
            "type": "naru_device_request",
            "endpoint": "http://127.0.0.1",
            "account_id": "account_1",
            "token": format!("device-1.{ADMIN}"),
            "operation": op,
        })
    }

    fn dispatch(surface: &str, input: &Value) -> Result<Value, String> {
        request(&serde_json::to_vec(input).unwrap(), surface)
    }

    fn mock(
        status: &'static str,
        reply: &'static str,
        expected_path: &'static str,
        expected_body: Option<Value>,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), expected_path);
            let mut authorization = false;
            let mut json_type = false;
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.trim_end().split_once(':').unwrap();
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = value.trim() == format!("Bearer device-1.{ADMIN}");
                } else if name.eq_ignore_ascii_case("content-type") {
                    json_type = value.trim() == "application/json";
                } else if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                } else {
                    assert!(!name.eq_ignore_ascii_case("cookie"));
                    assert!(!name.eq_ignore_ascii_case("proxy-authorization"));
                }
            }
            assert!(authorization);
            assert_eq!(json_type, expected_body.is_some());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            if let Some(expected) = expected_body {
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
            } else {
                assert!(body.is_empty());
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        });
        (url, server)
    }

    #[test]
    fn device_service_changes_are_a_device_only_get_with_a_fixed_query_and_no_body() {
        let mut request = input("object_changes");
        request["body"] = json!({"after": 18});
        let routed = |surface, value: &Value| {
            let input: Input = serde_json::from_value(value.clone()).unwrap();
            route(surface, &input)
        };
        let accepted = routed("cloud-sync", &request).unwrap();
        assert_eq!(accepted.method, Method::GET);
        assert_eq!(accepted.path, "/v1/accounts/account_1/changes");
        assert!(matches!(accepted.actor, Actor::Device));
        assert!(matches!(accepted.response, Response::Changes { after: 18 }));
        for surface in ["remote-tasks", "device-management", "conversation-share", "unknown"] {
            assert!(routed(surface, &request).is_err());
        }
        for field in ["object_id", "command_id"] {
            for value in [json!(null), json!("extra")] {
                let mut extra = request.clone();
                extra[field] = value;
                assert!(routed("cloud-sync", &extra).is_err());
            }
        }
        let mut absent = request.clone();
        absent.as_object_mut().unwrap().remove("body");
        assert!(routed("cloud-sync", &absent).is_err());
        for body in [
            json!(null),
            json!({}),
            json!({"after": -1}),
            json!({"after": "18"}),
            json!({"after": 18.5}),
            json!({"after": 9_007_199_254_740_992_u64}),
            json!({"after": 18, "limit": 1}),
        ] {
            let mut malformed = request.clone();
            malformed["body"] = body;
            assert!(routed("cloud-sync", &malformed).is_err());
        }
        let mut admin = request.clone();
        admin["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &admin), Err(TOKEN.into()));
        let mut unsafe_endpoint = request.clone();
        unsafe_endpoint["endpoint"] = json!("http://127.0.0.1?limit=99");
        assert_eq!(dispatch("cloud-sync", &unsafe_endpoint), Err(ENDPOINT.into()));

        let (url, server) = mock(
            "200 OK",
            r#"{"next_cursor":21,"has_more":false,"objects":[{"id":"saved","version":2,"cursor":21,"deleted":false,"value":{"kind":"naru_bookmark_v1","title":"Saved","url":"https://example.org/private"}}]}"#,
            "GET /v1/accounts/account_1/changes?after=18&limit=32 HTTP/1.1",
            None,
        );
        request["endpoint"] = json!(url);
        let result = dispatch("cloud-sync", &request);
        server.join().unwrap();
        assert_eq!(result.unwrap(), json!({"ok": true, "status": 200, "body": {
            "next_cursor": 21, "has_more": false,
            "changes": [{"id": "saved", "version": 2, "cursor": 21, "kind": "bookmark", "title": "Saved"}]
        }}));
    }

    #[test]
    fn device_service_preserves_conflict_body_and_empty_claim() {
        let body = json!({ "expected_version": 0, "value": null });
        let (url, server) = mock(
            "409 Conflict",
            r#"{"error":"version_conflict","current_version":2}"#,
            "PUT /v1/accounts/account_1/objects/bookmarks HTTP/1.1",
            Some(body.clone()),
        );
        let mut request = input("object_put");
        request["endpoint"] = json!(url);
        request["object_id"] = json!("bookmarks");
        request["body"] = body;
        assert_eq!(
            dispatch("cloud-sync", &request).unwrap(),
            json!({"ok":true, "status":409, "body":{"error":"version_conflict","current_version":2}})
        );
        server.join().unwrap();

        let body = json!({ "claim_id": "claim-2" });
        let (url, server) = mock(
            "204 No Content",
            "",
            "POST /v1/accounts/account_1/commands/claim HTTP/1.1",
            Some(body.clone()),
        );
        let mut request = input("command_claim");
        request["endpoint"] = json!(url);
        request["body"] = body;
        assert_eq!(
            dispatch("remote-tasks", &request).unwrap(),
            json!({"ok":true, "status":204, "body":null})
        );
        server.join().unwrap();
    }

    #[test]
    fn tab_group_copy_operation_is_a_fixed_cloud_sync_device_route() {
        let routed = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let list = input("tab_group_copies_list");
        let first = routed("cloud-sync", &list).unwrap();
        assert_eq!(first.path, "/v1/accounts/account_1/tab-group-copies");
        assert_eq!(first.method, Method::GET);
        assert!(matches!(first.actor, Actor::Device));
        let mut next = list.clone();
        next["object_id"] = json!("my-list-49");
        let page = routed("cloud-sync", &next).unwrap();
        assert_eq!(page.path, "/v1/accounts/account_1/tab-group-copies/after/my-list-49");
        assert_eq!(page.method, Method::GET);
        assert!(matches!(page.actor, Actor::Device));
        // The cursor is a transfer ID: no path tricks, uppercase, underscores, or out-of-range shapes.
        let long = "a".repeat(41);
        for bad in ["../objects/x", "My-List", "ab", "-abc", "abc-", "a_b_c", long.as_str()] {
            next["object_id"] = json!(bad);
            assert!(routed("cloud-sync", &next).is_err(), "{bad}");
        }
        next["object_id"] = json!("my-list-49");
        next["body"] = json!({});
        assert!(routed("cloud-sync", &next).is_err(), "list takes no body");
        let mut command = list.clone();
        command["command_id"] = json!("c1");
        assert!(routed("cloud-sync", &command).is_err());
        for surface in ["remote-tasks", "conversation-share", "unknown"] {
            assert!(routed(surface, &list).is_err(), "{surface}");
        }
        let mut admin = list.clone();
        admin["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &admin), Err(TOKEN.into()));
        // The bookmark list stays a separate, unchanged operation.
        assert_eq!(
            routed("cloud-sync", &input("bookmark_copies_list")).unwrap().path,
            "/v1/accounts/account_1/bookmark-copies"
        );
    }

    #[test]
    fn memory_copy_routes_are_device_scoped_and_check_text_before_sending() {
        let id = "m_0123456789abcdef0123456789abcdef";
        let parse = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let mut list = input("memory_copies_list");
        assert_eq!(parse("cloud-sync", &list).unwrap().path, "/v1/accounts/account_1/memory-copies");
        list["object_id"] = json!(id);
        assert!(parse("cloud-sync", &list).unwrap().path.ends_with(&format!("/after/{id}")));
        list["object_id"] = Value::Null;
        assert!(parse("cloud-sync", &list).is_err());

        let mut put = input("memory_copy_put");
        put["object_id"] = json!(id);
        put["body"] = json!({"expected_version": 1, "text": "회의록에는 요약을 넣는다."});
        let route = parse("cloud-sync", &put).unwrap();
        assert_eq!(route.method, Method::PUT);
        assert!(matches!(route.actor, Actor::Device));
        assert!(parse("remote-tasks", &put).is_err());
        put["body"]["text"] = json!("password: example-secret");
        assert!(parse("cloud-sync", &put).is_err());
        put["object_id"] = json!("other");
        put["operation"] = json!("memory_copy_delete");
        put["body"] = json!({"expected_version":1});
        assert!(parse("cloud-sync", &put).is_err());
    }

    #[test]
    fn shortcut_copy_operations_address_only_the_device_accounts_collection() {
        let saved = json!({"kind":"naru_newtab_shortcuts_v1","links":[{"title":"읽기","url":"https://example.test/"}]});
        for (operation, method, body) in [
            ("shortcuts_get", Method::GET, None),
            ("shortcuts_put", Method::PUT, Some(json!({"expected_version":0,"value":saved}))),
            ("shortcuts_delete", Method::DELETE, Some(json!({"expected_version":1}))),
        ] {
            let mut request = input(operation);
            if let Some(body) = body { request["body"] = body; }
            let mut data: Input = serde_json::from_value(request).unwrap();
            let matched = route("cloud-sync", &data).unwrap();
            assert_eq!(matched.method, method);
            assert_eq!(matched.path, "/v1/accounts/account_1/newtab-shortcuts");
            assert!(matches!(matched.actor, Actor::Device));
            assert!(route("device-management", &data).is_err());
            data.object_id = Some(Some("naru-newtab-shortcuts-v1".into()));
            assert!(route("cloud-sync", &data).is_err());
        }
        let mut delete = input("shortcuts_delete");
        delete["body"] = json!({"expected_version":0});
        assert!(route("cloud-sync", &serde_json::from_value(delete).unwrap()).is_err());
    }

    #[test]
    fn shortcut_change_metadata_uses_the_dedicated_device_route_and_scrubs_link_details() {
        const PATH: &str = "GET /v1/accounts/account_1/newtab-shortcuts HTTP/1.1";
        let mut request = input("shortcut_change_metadata");
        let data: Input = serde_json::from_value(request.clone()).unwrap();
        assert!(route("cloud-sync", &data).is_ok());
        for surface in ["remote-tasks", "device-management", "conversation-share"] {
            assert!(route(surface, &data).is_err());
        }
        for (field, value) in [
            ("object_id", json!(copy_wire::SHORTCUTS_ID)),
            ("object_id", Value::Null),
            ("command_id", Value::Null),
            ("body", json!({})),
            ("body", Value::Null),
        ] {
            let mut invalid = request.clone();
            invalid[field] = value;
            let data: Input = serde_json::from_value(invalid).unwrap();
            assert!(route("cloud-sync", &data).is_err());
        }
        let mut admin = request.clone();
        admin["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &admin), Err(TOKEN.into()));

        let (url, server) = mock(
            "200 OK",
            r#"{"id":"naru-newtab-shortcuts-v1","version":42,"deleted":false,"value":{"kind":"naru_newtab_shortcuts_v1","links":[{"title":"Private label","url":"HTTPS://EXAMPLE.ORG/private"}]}}"#,
            PATH,
            None,
        );
        request["endpoint"] = json!(url);
        assert_eq!(
            dispatch("cloud-sync", &request).unwrap(),
            json!({"ok": true, "status": 200, "body": {
                "id": copy_wire::SHORTCUTS_ID, "version": 42, "deleted": false,
            }})
        );
        server.join().unwrap();

        let (url, server) = mock("404 Not Found", r#"{"error":"unsupported"}"#, PATH, None);
        request["endpoint"] = json!(url);
        assert_eq!(
            dispatch("cloud-sync", &request).unwrap(),
            json!({"ok": true, "status": 404, "body": null})
        );
        server.join().unwrap();
    }

    #[test]
    fn shortcut_change_metadata_validates_empty_live_and_deleted_envelopes() {
        let id = copy_wire::SHORTCUTS_ID;
        let project = |value: Value| project_shortcut_metadata(200, value.to_string().as_bytes());
        let copy = |version: u64, deleted: bool, value| {
            json!({"id": id, "version": version, "deleted": deleted, "value": value})
        };
        let links = json!({
            "kind": "naru_newtab_shortcuts_v1",
            "links": [{"title": "Read", "url": "https://example.org/"}],
        });
        for (version, deleted, value) in [
            (0, false, Value::Null),
            (1, false, links.clone()),
            (2, true, Value::Null),
        ] {
            assert_eq!(
                project(copy(version, deleted, value)),
                Some(json!({"id": id, "version": version, "deleted": deleted}))
            );
        }
        let mut wrong_id = copy(1, false, links.clone());
        wrong_id["id"] = json!("foreign");
        let mut cursor = copy(1, false, links.clone());
        cursor["cursor"] = json!(1);
        let mut bad_url = links.clone();
        bad_url["links"][0]["url"] = json!("https://user:password@example.org/");
        for invalid in [
            wrong_id,
            cursor,
            json!({"id": id, "version": 0, "deleted": false}),
            copy(0, true, Value::Null),
            copy(0, false, links.clone()),
            copy(1, false, Value::Null),
            copy(1, false, bad_url),
            copy(1, true, links),
            copy(9_007_199_254_740_992, true, Value::Null),
        ] {
            assert!(project(invalid).is_none());
        }
        assert!(project_shortcut_metadata(204, b"").is_none());
    }

    #[test]
    fn bookmark_copy_operations_are_fixed_cloud_sync_device_routes() {
        let routed = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let list = input("bookmark_copies_list");
        let first = routed("cloud-sync", &list).unwrap();
        assert_eq!(first.path, "/v1/accounts/account_1/bookmark-copies");
        assert_eq!(first.method, Method::GET);
        assert!(matches!(first.actor, Actor::Device));
        let mut next = list.clone();
        next["object_id"] = json!("b49");
        let page = routed("cloud-sync", &next).unwrap();
        assert_eq!(page.path, "/v1/accounts/account_1/bookmark-copies/after/b49");
        assert_eq!(page.method, Method::GET);
        next["object_id"] = json!("../objects/x");
        assert!(routed("cloud-sync", &next).is_err());
        next["object_id"] = json!("b49");
        next["body"] = json!({});
        assert!(routed("cloud-sync", &next).is_err(), "list takes no body");
        let mut command = list.clone();
        command["command_id"] = json!("c1");
        assert!(routed("cloud-sync", &command).is_err());
        for surface in ["remote-tasks", "conversation-share", "unknown"] {
            assert!(routed(surface, &list).is_err(), "{surface}");
        }
        let mut admin = list.clone();
        admin["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &admin), Err(TOKEN.into()));

        let mut delete = input("object_delete");
        delete["object_id"] = json!("bookmarks");
        delete["body"] = json!({"expected_version": 3});
        let route = routed("cloud-sync", &delete).unwrap();
        assert_eq!(route.path, "/v1/accounts/account_1/objects/bookmarks");
        assert_eq!(route.method, Method::DELETE);
        assert!(matches!(route.actor, Actor::Device));
        for body in [
            json!({"expected_version": 0}),
            json!({"expected_version": -1}),
            json!({"expected_version": "3"}),
            json!({"expected_version": 3, "value": null}),
            json!({}),
            json!(3),
        ] {
            delete["body"] = body;
            assert!(routed("cloud-sync", &delete).is_err(), "{delete}");
        }
        delete["body"] = json!({"expected_version": 3});
        let mut no_object = delete.clone();
        no_object.as_object_mut().unwrap().remove("object_id");
        assert!(routed("cloud-sync", &no_object).is_err());
        assert!(routed("remote-tasks", &delete).is_err());
        assert!(routed("conversation-share", &delete).is_err());
        delete["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &delete), Err(TOKEN.into()));

        let body = json!({"expected_version": 3});
        let (url, server) = mock(
            "409 Conflict",
            r#"{"error":"version_conflict","current_version":4}"#,
            "DELETE /v1/accounts/account_1/objects/bookmarks HTTP/1.1",
            Some(body.clone()),
        );
        let mut request = input("object_delete");
        request["endpoint"] = json!(url);
        request["object_id"] = json!("bookmarks");
        request["body"] = body;
        assert_eq!(
            dispatch("cloud-sync", &request).unwrap(),
            json!({"ok":true, "status":409, "body":{"error":"version_conflict","current_version":4}})
        );
        server.join().unwrap();
    }

    #[test]
    fn device_management_routes_are_exact_admin_only_and_surface_bound() {
        let routed = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let list = input("device_list");
        let listed = routed("device-management", &list).unwrap();
        assert_eq!((listed.method.clone(), listed.path.as_str()), (Method::GET, "/v1/accounts/account_1/devices"));
        assert!(matches!(listed.actor, Actor::Admin));

        let mut revoke = input("device_revoke");
        revoke["object_id"] = json!("desk-1");
        let route = routed("device-management", &revoke).unwrap();
        assert_eq!((route.method.clone(), route.path.as_str()), (Method::DELETE, "/v1/accounts/account_1/devices/desk-1"));
        assert!(matches!(route.actor, Actor::Admin));
        // Revocation exists on this surface only.
        for surface in ["remote-tasks", "cloud-sync", "conversation-share", "unknown", ""] {
            assert!(routed(surface, &revoke).is_err(), "{surface}");
        }
        for cloud in ["cloud-sync", "conversation-share"] {
            assert!(routed(cloud, &list).is_err(), "{cloud}");
        }
        // Exact shape: an object is required and nothing else may ride along.
        let mut bad = revoke.clone();
        bad.as_object_mut().unwrap().remove("object_id");
        assert!(routed("device-management", &bad).is_err());
        for (field, value) in [("object_id", json!("../x")), ("object_id", json!("a/b")), ("command_id", json!("c1")), ("body", json!({}))] {
            let mut bad = revoke.clone();
            bad[field] = value;
            assert!(routed("device-management", &bad).is_err(), "{field}");
        }
        // No command or other operation is reachable from this surface.
        for operation in ["command_enqueue", "command_claim", "command_cancel", "command_get", "object_put", "share_create", "share_revoke"] {
            let mut other = input(operation);
            other["object_id"] = json!("x");
            other["command_id"] = json!("x");
            other["body"] = json!({"target":"x","payload":{"kind":"device_info"}});
            assert!(routed("device-management", &other).is_err(), "{operation}");
        }
        // A device token cannot manage devices; only the administrator secret can.
        assert_eq!(dispatch("device-management", &revoke), Err(TOKEN.into()));
        let mut list_with_device = list.clone();
        list_with_device["token"] = json!(format!("device-1.{ADMIN}"));
        assert_eq!(dispatch("device-management", &list_with_device), Err(TOKEN.into()));
    }

    #[test]
    fn recovery_operations_only_accept_owner_page_credentials_and_exact_requests() {
        for (op, method, suffix, body) in [
            ("recovery_key_status", Method::GET, "recovery-key", None),
            ("recovery_key_set", Method::PUT, "recovery-key", Some(json!({"expected_version":0,"recovery_secret":ADMIN}))),
            ("account_recover", Method::POST, "recover", Some(json!({"admin_secret":ADMIN}))),
        ] {
            let mut value = input(op);
            if let Some(body) = body {
                value["body"] = body;
            }
            let parse = |value: &Value| serde_json::from_value::<Input>(value.clone()).unwrap();
            let accepted = route("device-management", &parse(&value)).unwrap();
            assert_eq!(accepted.method, method);
            assert_eq!(accepted.path, format!("/v1/accounts/account_1/{suffix}"));
            assert_eq!(dispatch("device-management", &value), Err(TOKEN.into()));
            for page in ["remote-tasks", "cloud-sync", "conversation-share"] {
                assert!(route(page, &parse(&value)).is_err());
            }
            for key in ["object_id", "command_id"] {
                let mut extra = value.clone();
                extra[key] = json!("other");
                assert!(route("device-management", &parse(&extra)).is_err());
            }
            value["body"]["extra"] = json!(true);
            assert!(route("device-management", &parse(&value)).is_err());
        }
    }

    #[test]
    fn account_creation_is_scoped_to_the_owner_page_and_selected_account() {
        let routed = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let mut create = input("account_create");
        create["body"] = json!({"account_id":"account_1","admin_secret":ADMIN});
        let accepted = routed("device-management", &create).unwrap();
        assert_eq!((accepted.method, accepted.path.as_str()), (Method::POST, "/v1/accounts"));
        assert_eq!(dispatch("device-management", &create), Err(TOKEN.into()));
        for surface in ["cloud-sync", "remote-tasks", "conversation-share"] {
            assert!(routed(surface, &create).is_err());
        }
        for (field, value) in [
            ("object_id", json!("extra")),
            ("command_id", json!("extra")),
            ("body", json!({"account_id":"other","admin_secret":ADMIN})),
            ("body", json!({"account_id":"account_1","admin_secret":"short"})),
            ("body", json!({"account_id":"account_1","admin_secret":ADMIN,"extra":1})),
        ] {
            let mut invalid = create.clone();
            invalid[field] = value;
            assert!(routed("device-management", &invalid).is_err(), "{field}");
        }
    }

    #[test]
    fn device_registration_is_an_owner_only_request_for_one_selected_device() {
        let routed = |surface: &str, value: &Value| {
            route(surface, &serde_json::from_value::<Input>(value.clone()).unwrap())
        };
        let mut registration = input("device_register");
        registration["object_id"] = json!("home-pc");
        registration["body"] = json!({"label":"두 번째 기기","device_secret":URL_SAFE_NO_PAD.encode([7; 32])});
        let request = routed("device-management", &registration).unwrap();
        assert_eq!(request.method, Method::PUT);
        assert_eq!(request.path, "/v1/accounts/account_1/devices/home-pc");
        assert!(matches!(request.actor, Actor::Admin));
        assert_eq!(dispatch("device-management", &registration), Err(TOKEN.into()));
        for surface in ["remote-tasks", "cloud-sync", "conversation-share"] {
            assert!(routed(surface, &registration).is_err());
        }
        for invalid in [
            json!({"label":" ","device_secret":ADMIN}),
            json!({"label":"한".repeat(27),"device_secret":ADMIN}),
            json!({"label":"a","device_secret":"short"}),
            json!({"label":"a","device_secret":ADMIN,"extra":1}),
        ] {
            registration["body"] = invalid;
            assert!(routed("device-management", &registration).is_err());
        }
    }

    #[test]
    fn device_revoke_sends_one_bodyless_delete_with_the_admin_secret() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), "DELETE /v1/accounts/account_1/devices/desk-1 HTTP/1.1");
            let mut authorized = false;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.trim_end().split_once(':').unwrap();
                if name.eq_ignore_ascii_case("authorization") {
                    authorized = value.trim() == format!("Bearer {ADMIN}");
                }
                assert!(!name.eq_ignore_ascii_case("content-type"));
            }
            assert!(authorized);
            let reply = r#"{"id":"desk-1","revoked":true}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        });
        let mut request = input("device_revoke");
        request["endpoint"] = json!(url);
        request["token"] = json!(ADMIN);
        request["object_id"] = json!("desk-1");
        assert_eq!(
            dispatch("device-management", &request).unwrap(),
            json!({"ok":true, "status":200, "body":{"id":"desk-1","revoked":true}})
        );
        server.join().unwrap();
    }

    #[test]
    fn device_service_rejects_ambiguous_endpoints() {
        for invalid in [
            "http://example.com",
            "https://@example.com",
            "https://a:b@example.com",
            "https://example.com/path",
            "https://example.com/x/..",
            "https://example.com/?",
            "https://example.com/#",
            "https://example.com//",
            " https://example.com/",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
        for valid in [
            "https://example.com",
            "http://localhost:48730/",
            "http://[::1]",
        ] {
            assert!(endpoint(valid).is_ok(), "{valid}");
        }
    }

    #[test]
    fn share_operations_only_accept_reviewed_text_on_their_own_page() {
        let mut value = input("share_create");
        let body = json!({"id":"s1","share_secret":"ab".repeat(32),"ttl_seconds":86400,
            "title":"공유","messages":[{"role":"user","text":"안녕하세요"}]});
        value["body"] = body;
        let parsed: Input = serde_json::from_value(value.clone()).unwrap();
        let create = route("conversation-share", &parsed).unwrap();
        assert_eq!(create.path, "/v1/accounts/account_1/shares");
        assert_eq!(create.method, Method::POST);
        assert!(route("cloud-sync", &parsed).is_err());
        for invalid in [json!({"role":"system","text":"internal"}), json!({"role":"user","text":"ok","tool":"internal"}), json!({"role":"assistant","text":"문".repeat(3000)})] {
            value["body"]["messages"] = json!([invalid]);
            assert!(route("conversation-share", &serde_json::from_value(value.clone()).unwrap()).is_err());
        }
        let mut revoke = input("share_revoke");
        revoke["object_id"] = json!("s1");
        assert_eq!(route("conversation-share", &serde_json::from_value(revoke).unwrap()).unwrap().method, Method::DELETE);
        let list = serde_json::from_value(input("share_list")).unwrap();
        assert_eq!(route("conversation-share", &list).unwrap().method, Method::GET);
    }

    #[test]
    fn device_service_limits_operations_ids_and_enqueued_data() {
        let mut request = input("command_enqueue");
        request["token"] = json!(ADMIN);
        request["command_id"] = json!("id-1");
        request["body"] = json!({"target":"receiver","payload":{"kind":"device_info"}});
        let valid: Input = serde_json::from_value(request.clone()).unwrap();
        assert!(route("remote-tasks", &valid).is_ok());
        assert!(route("cloud-sync", &valid).is_err());

        for payload in [
            json!({"kind":"device_info","text":"extra"}),
            json!({"kind":"count_text","text":"🙂".repeat(2049)}),
            json!({"kind":"count_text","text":false}),
            json!({"kind":"shell"}),
            json!(["device_info"]),
        ] {
            request["body"]["payload"] = payload;
            assert_eq!(dispatch("remote-tasks", &request), Err(INVALID.into()));
        }
        assert!(valid_payload(
            &json!({"kind":"count_text","text":"🙂".repeat(2048)})
        ));

        request["body"]["payload"] = json!({"kind":"device_info"});
        request["command_id"] = json!("id/../claim");
        assert_eq!(dispatch("remote-tasks", &request), Err(INVALID.into()));
        assert!(bearer(&format!("device-1.{ADMIN}"), Actor::Device).is_ok());
        assert!(bearer(&format!("{ADMIN}\r\nX-Extra: surprise"), Actor::Admin).is_err());
        assert!(bearer(ADMIN, Actor::Device).is_err());
    }

    #[test]
    fn device_service_accepts_only_web_links_and_receipts() {
        let parse = |request: &Value| {
            route("remote-tasks", &serde_json::from_value(request.clone()).unwrap())
        };
        let mut enqueue = input("command_enqueue");
        enqueue["token"] = json!(ADMIN);
        enqueue["command_id"] = json!("link-1");
        for url in [
            "https://example.com/보낸주소?x=1&y=2#section",
            "HTTP://[::1]:8080/page",
            "https://example.com/@team?email=a@b",
        ] {
            enqueue["body"] = json!({"target":"receiver","payload":{"kind":"share_link","url":url}});
            assert!(parse(&enqueue).is_ok(), "{url:?}");
        }
        for url in [
            "javascript:alert(1)",
            "file:///tmp/file",
            "//example.com",
            "https:///example.com",
            "https://user:pass@example.com",
            "https://@example.com",
            "https://exam\nple.com",
            "https://example.com/한\u{0085}글",
            "https://example.com/한\u{202e}글",
            "https://example.com\\path",
            "https://example.com/a b",
            "https://",
        ] {
            enqueue["body"]["payload"]["url"] = json!(url);
            assert_eq!(dispatch("remote-tasks", &enqueue), Err(INVALID.into()), "{url:?}");
        }
        enqueue["body"]["payload"]["url"] = json!(format!("https://example.com/{}", "🙂".repeat(2048)));
        assert_eq!(dispatch("remote-tasks", &enqueue), Err(INVALID.into()));
        enqueue["body"]["payload"] = json!({"kind":"share_link","url":"https://example.com","args":[]});
        assert_eq!(dispatch("remote-tasks", &enqueue), Err(INVALID.into()));

        let mut complete = input("command_complete");
        complete["token"] = json!(format!("receiver.{ADMIN}"));
        complete["command_id"] = json!("link-1");
        for result in [
            json!({"outcome":"completed","kind":"share_link"}),
            json!({"outcome":"completed","kind":"count_text","count":0}),
            json!({"outcome":"completed","kind":"device_info","version":"1.0","capabilities":["device_info","count_text"]}),
            json!({"outcome":"completed","kind":"device_info","version":"2.0","capabilities":["device_info","count_text","share_link"]}),
            json!({"outcome":"rejected","reason":"unsupported"}),
        ] {
            complete["body"] = json!({"claim_id":"claim-1","result":result});
            assert!(parse(&complete).is_ok(), "{result:?}");
        }
        for result in [
            json!({"outcome":"completed","kind":"share_link","url":"https://example.com"}),
            json!({"outcome":"completed","kind":"share_link","opened":true}),
            json!({"outcome":"completed","kind":"shell"}),
            json!({"outcome":"rejected","reason":"unsupported","kind":"share_link"}),
        ] {
            complete["body"]["result"] = result;
            assert_eq!(dispatch("remote-tasks", &complete), Err(INVALID.into()));
        }
    }

    #[test]
    fn device_service_does_not_follow_redirects() {
        // The destination is intentionally unreachable: following it would return a connection error.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert!(!line.is_empty());
            }
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let mut request = input("object_get");
        request["endpoint"] = json!(url);
        request["object_id"] = json!("bookmarks");
        assert_eq!(
            dispatch("cloud-sync", &request).unwrap(),
            json!({"ok":true, "status":302, "body":null})
        );
        server.join().unwrap();
    }

    #[test]
    fn merkle_routes_enforce_surface_device_actor_and_strict_projection() {
        // Surface isolation: only `cloud-sync`, never `remote-tasks` or `device-management`,
        // and only Actor::Device (no bare Admin token).
        let mut root_req = input("merkle_root");
        assert!(route("cloud-sync", &serde_json::from_value(root_req.clone()).unwrap()).is_ok());
        assert_eq!(dispatch("remote-tasks", &root_req), Err(INVALID.into()));
        assert_eq!(dispatch("device-management", &root_req), Err(INVALID.into()));

        root_req["token"] = json!(ADMIN);
        assert_eq!(dispatch("cloud-sync", &root_req), Err(TOKEN.into()));

        let mut node_req = input("merkle_node");
        node_req["object_id"] = json!("ab");
        assert!(route("cloud-sync", &serde_json::from_value(node_req.clone()).unwrap()).is_ok());
        for bad_prefix in ["", "ABC", "abc", "../", "0g"] {
            node_req["object_id"] = json!(bad_prefix);
            assert_eq!(dispatch("cloud-sync", &node_req), Err(INVALID.into()));
        }

        let mut leaf_req = input("merkle_leaves");
        leaf_req["object_id"] = json!("0af");
        assert!(route("cloud-sync", &serde_json::from_value(leaf_req.clone()).unwrap()).is_ok());
        for bad_prefix in ["ab", "0af1", "0AF", "../"] {
            leaf_req["object_id"] = json!(bad_prefix);
            assert_eq!(dispatch("cloud-sync", &leaf_req), Err(INVALID.into()));
        }

        let leaf_id = "bookmark-sync-1";
        let leaf_key = merkle::object_merkle_key(leaf_id);
        let bucket = &leaf_key[..merkle::MERKLE_DEPTH];
        let hash = "a".repeat(64);
        let child_hash = "b".repeat(64);

        let root_reply = json!({
            "prefix": "",
            "hash_hex": hash,
            "item_count": 1,
            "children": [{"prefix": &bucket[..1], "hash_hex": child_hash, "item_count": 1}],
        })
        .to_string();
        let (url, server) = mock(
            "200 OK",
            Box::leak(root_reply.into_boxed_str()),
            "GET /v1/accounts/account_1/merkle HTTP/1.1",
            None,
        );
        let mut live_root = input("merkle_root");
        live_root["endpoint"] = json!(url);
        let resp = dispatch("cloud-sync", &live_root).unwrap();
        assert_eq!(resp["status"], 200);
        assert_eq!(resp["body"]["hash_hex"], hash);
        server.join().unwrap();

        let (url404, server404) = mock(
            "404 Not Found",
            r#"{"error":"not_found"}"#,
            "GET /v1/accounts/account_1/merkle HTTP/1.1",
            None,
        );
        live_root["endpoint"] = json!(url404);
        assert_eq!(
            dispatch("cloud-sync", &live_root).unwrap(),
            json!({"ok": true, "status": 404, "body": null})
        );
        server404.join().unwrap();

        let (url204, server204) = mock(
            "204 No Content",
            "",
            "GET /v1/accounts/account_1/merkle HTTP/1.1",
            None,
        );
        live_root["endpoint"] = json!(url204);
        assert_eq!(dispatch("cloud-sync", &live_root), Err(CONNECTION.into()));
        server204.join().unwrap();

        let leaves_reply = json!([{
            "id": leaf_id,
            "version": 2,
            "cursor": 9,
            "deleted": false,
            "content_sha256": hash,
        }])
        .to_string();
        let expected_line: &'static str = Box::leak(
            format!("GET /v1/accounts/account_1/merkle/{bucket} HTTP/1.1").into_boxed_str(),
        );
        let (url_leaves, server_leaves) = mock(
            "200 OK",
            Box::leak(leaves_reply.into_boxed_str()),
            expected_line,
            None,
        );
        let mut live_leaves = input("merkle_leaves");
        live_leaves["endpoint"] = json!(url_leaves);
        live_leaves["object_id"] = json!(bucket);
        let projected = dispatch("cloud-sync", &live_leaves).unwrap();
        assert_eq!(projected["status"], 200);
        assert_eq!(projected["body"]["prefix"], bucket);
        assert_eq!(projected["body"]["leaves"][0]["id"], leaf_id);
        server_leaves.join().unwrap();
    }

    #[test]
    fn device_service_validates_open_url_payload_and_capabilities() {
        assert!(valid_payload(
            &json!({"kind": "open_url", "url": "https://example.com/path", "profile_id": "work"})
        ));
        assert!(valid_payload(
            &json!({"kind": "open_url", "url": "https://example.com/path"})
        ));
        assert!(!valid_payload(
            &json!({"kind": "open_url", "url": "javascript:alert(1)"})
        ));
        assert!(valid_task_result(
            &json!({"outcome": "completed", "kind": "open_url"})
        ));
        assert!(valid_task_result(&json!({
            "outcome": "completed",
            "kind": "device_info",
            "version": "0.13.0",
            "capabilities": ["device_info", "count_text", "share_link", "open_url"]
        })));
    }

    #[test]
    fn channels_surface_enforces_rbac_ssrf_and_handle_request_roundtrip() {
        const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        // Surface isolation: channels operations are rejected on cloud-sync/remote-tasks.
        let events_req = input("webhook_events_list");
        assert_eq!(dispatch("cloud-sync", &events_req), Err(INVALID.into()));
        assert_eq!(dispatch("remote-tasks", &events_req), Err(INVALID.into()));

        // Admin cannot call device-only webhook_events_list.
        let mut admin_events = events_req.clone();
        admin_events["token"] = json!(ADMIN);
        assert_eq!(
            handle_request(&serde_json::to_vec(&admin_events).unwrap(), "channels"),
            Err(TOKEN.into())
        );

        // Device cannot call admin-only channel_reply_approve or channel_upsert.
        let mut dev_approve = input("channel_reply_approve");
        dev_approve["object_id"] = json!("ch_1");
        dev_approve["command_id"] = json!("rep_1");
        assert_eq!(
            handle_request(&serde_json::to_vec(&dev_approve).unwrap(), "channels"),
            Err(TOKEN.into())
        );

        // SSRF outbound_url rejected on channel_upsert before network.
        let mut bad_ch = input("channel_upsert");
        bad_ch["token"] = json!(ADMIN);
        bad_ch["object_id"] = json!("ch_1");
        bad_ch["body"] = json!({
            "kind": "slack",
            "label": "Ops",
            "outbound_url": "https://127.0.0.1/hook",
            "signing_key_hex": KEY_HEX,
            "enabled": true
        });
        assert_eq!(
            handle_request(&serde_json::to_vec(&bad_ch).unwrap(), "channels"),
            Err(INVALID.into())
        );

        // Live mock roundtrip via handle_request("channels") for device webhook_events_list.
        let (url, server) = mock(
            "200 OK",
            r#"{"events":[]}"#,
            "GET /v1/accounts/account_1/webhooks/events HTTP/1.1",
            None,
        );
        let mut live = input("webhook_events_list");
        live["endpoint"] = json!(url);
        let resp = handle_request(&serde_json::to_vec(&live).unwrap(), "channels").unwrap();
        assert_eq!(resp["ok"], json!(true));
        assert_eq!(resp["status"], json!(200));
        assert_eq!(resp["body"]["events"], json!([]));
        server.join().unwrap();
    }
}
