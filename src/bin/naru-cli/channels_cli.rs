//! Read-only channel, webhook, and outbound reply inspection for `naru-cli`.
//!
//! Reads `<profile>/naru/channels.json` through anti-reparse / anti-hardlink checks,
//! never writes to disk, never launches a browser, and projects strictly redacted DTOs
//! with zero secrets or raw reply bodies.

use naru_browser::{
    channels::{self, ChannelsState, LocalChannelKind, PendingOutboundReply},
    shell_core::DATA_DIR_NAME,
};
use serde::Serialize;
use serde_json::json;
use std::{
    io::{Read, Write},
    path::Path,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::Url;

use super::{profile_file, verify_single_link_regular_file, BAD_ARGS, OUTPUT_ERROR};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    List,
    Webhooks,
    Replies,
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["list"] => Ok(Command::List),
        ["webhooks"] => Ok(Command::Webhooks),
        ["replies"] => Ok(Command::Replies),
        _ => Err(BAD_ARGS),
    }
}

#[derive(Debug, Serialize)]
struct ChannelDto {
    id: String,
    kind: &'static str,
    label: String,
    outbound_url: Option<String>,
    sender_allowlist_count: usize,
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct WebhookDto {
    hook_id: String,
    label: String,
    routine_id: String,
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct ReplyDto {
    id: String,
    channel_id: String,
    recipient_id: String,
    created_at_unix: u64,
    approved_at_unix: Option<u64>,
    in_flight_since_unix: Option<u64>,
    dispatched_at_unix: Option<u64>,
    attempt_count: u32,
    status: &'static str,
}

fn channel_kind_str(kind: LocalChannelKind) -> &'static str {
    match kind {
        LocalChannelKind::Slack => "slack",
        LocalChannelKind::Discord => "discord",
        LocalChannelKind::Telegram => "telegram",
        LocalChannelKind::GenericWebhook => "generic_webhook",
    }
}

fn reply_status(reply: &PendingOutboundReply) -> &'static str {
    if reply.dispatched_at_unix.is_some() {
        "dispatched"
    } else if reply.in_flight_since_unix.is_some() {
        "in_flight"
    } else if reply.approved_at_unix.is_some() {
        "approved"
    } else {
        "pending_approval"
    }
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch.general_category(), GeneralCategory::Format)
                && !channels::is_bidi_or_format_char(ch)
        })
        .collect()
}

fn format_http_origin(parsed: &Url) -> Option<String> {
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    Some(sanitize_text(&origin))
}

/// Redacts outbound webhook/subscription URLs down to their `http`/`https` origin only
/// (stripping credentials, path tokens, queries, and fragments). Fails closed to `"[redacted-url]"`.
pub(super) fn redact_outbound_url(raw: &str) -> String {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return "[redacted-url]".to_owned();
    };
    format_http_origin(&parsed).unwrap_or_else(|| "[redacted-url]".to_owned())
}

/// Redacts workspace tab URLs using strict scheme allowlists (`about:blank`,
/// `chrome-extension://<id>/<page>` without query/fragment, or `http`/`https` origin only).
pub(super) fn redact_workspace_tab_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_owned();
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return "[redacted-url]".to_owned();
    };
    if parsed.scheme() == "chrome-extension" {
        if let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) {
            let safe_path = parsed.path();
            return sanitize_text(&format!("chrome-extension://{host}{safe_path}"));
        }
        return "[redacted-url]".to_owned();
    }
    format_http_origin(&parsed).unwrap_or_else(|| "[redacted-url]".to_owned())
}

/// Redacts a custom search engine URL template to its strict `https` origin plus whether `{query}` is present.
pub(super) fn redact_search_template_url(raw: &str) -> (String, bool) {
    let has_query_placeholder = raw.contains("{query}");
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return ("[redacted-url]".to_owned(), false);
    };
    if parsed.scheme() != "https" {
        return ("[redacted-url]".to_owned(), false);
    }
    match format_http_origin(&parsed) {
        Some(origin) => (origin, has_query_placeholder),
        None => ("[redacted-url]".to_owned(), false),
    }
}

fn load_channels_state(profile: &Path) -> Result<ChannelsState, String> {
    let Some((file, path)) =
        profile_file::open(profile, &[DATA_DIR_NAME], channels::CHANNELS_FILE, "채널 설정 파일")?
    else {
        return Ok(ChannelsState::default());
    };
    verify_single_link_regular_file(&file, "채널 설정 파일", &path)?;

    let max_bytes = channels::MAX_CHANNELS_FILE_BYTES;
    let mut bytes = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error("채널 설정 파일", &path, err))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "채널 설정 파일 크기가 허용 상한({max_bytes}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    let state: ChannelsState = serde_json::from_slice(&bytes)
        .map_err(|_| format!("채널 설정 파일 형식이 손상되었습니다 ({}).", path.display()))?;
    if state.version != channels::CHANNELS_SCHEMA_VERSION {
        return Err(format!(
            "지원하지 않는 채널 설정 버전입니다 ({}).",
            state.version
        ));
    }
    Ok(state)
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    let state = load_channels_state(profile)?;
    let write_res = match command {
        Command::List => {
            let items: Vec<ChannelDto> = state
                .channels
                .iter()
                .map(|ch| ChannelDto {
                    id: sanitize_text(&ch.id),
                    kind: channel_kind_str(ch.kind),
                    label: sanitize_text(&ch.label),
                    outbound_url: ch.outbound_url.as_deref().map(redact_outbound_url),
                    sender_allowlist_count: ch.sender_allowlist.len(),
                    enabled: ch.enabled,
                })
                .collect();
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "channels": items, "total": items.len() })
                )
            } else if items.is_empty() {
                writeln!(output, "등록된 채널이 없습니다.")
            } else {
                items.iter().try_for_each(|item| {
                    let state_label = if item.enabled { "enabled" } else { "disabled" };
                    let url_display = item.outbound_url.as_deref().unwrap_or("-");
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}\t{}",
                        item.id, item.kind, state_label, item.label, url_display
                    )
                })
            }
        }
        Command::Webhooks => {
            let items: Vec<WebhookDto> = state
                .webhooks
                .iter()
                .map(|hook| WebhookDto {
                    hook_id: sanitize_text(&hook.hook_id),
                    label: sanitize_text(&hook.label),
                    routine_id: sanitize_text(&hook.routine_id),
                    enabled: hook.enabled,
                })
                .collect();
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "webhooks": items, "total": items.len() })
                )
            } else if items.is_empty() {
                writeln!(output, "등록된 웹훅이 없습니다.")
            } else {
                items.iter().try_for_each(|item| {
                    let state_label = if item.enabled { "enabled" } else { "disabled" };
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}",
                        item.hook_id, state_label, item.routine_id, item.label
                    )
                })
            }
        }
        Command::Replies => {
            let items: Vec<ReplyDto> = state
                .pending_replies
                .iter()
                .map(|reply| ReplyDto {
                    id: sanitize_text(&reply.id),
                    channel_id: sanitize_text(&reply.channel_id),
                    recipient_id: sanitize_text(&reply.recipient_id),
                    created_at_unix: reply.created_at_unix,
                    approved_at_unix: reply.approved_at_unix,
                    in_flight_since_unix: reply.in_flight_since_unix,
                    dispatched_at_unix: reply.dispatched_at_unix,
                    attempt_count: reply.attempt_count,
                    status: reply_status(reply),
                })
                .collect();
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "replies": items, "total": items.len() })
                )
            } else if items.is_empty() {
                writeln!(output, "대기 중인 응답이 없습니다.")
            } else {
                items.iter().try_for_each(|item| {
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}",
                        item.id, item.channel_id, item.recipient_id, item.status
                    )
                })
            }
        }
    };
    write_res.map_err(|_| OUTPUT_ERROR.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use serde_json::Value;
    use std::{ffi::OsString, fs, path::PathBuf};
    use uuid::Uuid;

    struct TempProfile(PathBuf);
    impl TempProfile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-channels-cli-{}", Uuid::new_v4())))
        }
        fn write_channels(&self, payload: &Value) {
            let dir = self.0.join(DATA_DIR_NAME);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(channels::CHANNELS_FILE), payload.to_string()).unwrap();
        }
        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(argv, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }
    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn channels_cli_projects_redacted_dtos_and_strips_url_secrets() {
        let profile = TempProfile::new();
        // Empty profile does not create files or directories
        let (code, out, err) = profile.invoke(&["--json", "channels", "list"]);
        assert_eq!(code, 0, "{err}");
        let empty: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["total"], 0);
        assert!(!profile.0.exists());

        profile.write_channels(&json!({
            "version": 1,
            "webhooks": [{
                "hook_id": "wh_1",
                "label": "배포 알림",
                "routine_id": "r_00000000000040008000000000000001",
                "enabled": true
            }],
            "channels": [{
                "id": "ch_slack",
                "kind": "slack",
                "label": "Ops 채널",
                "outbound_url": "https://user:supersecret@hooks.example.com/services/T1/SECRET_PATH_TOKEN?token=leak123#frag",
                "sender_allowlist": ["U12345"],
                "enabled": true
            }],
            "seen_deliveries": ["del_1"],
            "pending_replies": [{
                "id": "rep_1",
                "channel_id": "ch_slack",
                "recipient_id": "U12345",
                "text": "TOP_SECRET_REPLY_BODY_DO_NOT_LEAK",
                "created_at_unix": 1700000000,
                "approved_at_unix": 1700000010,
                "dispatched_at_unix": null
            }, {
                "id": "rep_2",
                "channel_id": "ch_slack",
                "recipient_id": "U12345",
                "text": "TOP_SECRET_INFLIGHT_BODY_DO_NOT_LEAK",
                "created_at_unix": 1700000020,
                "approved_at_unix": 1700000030,
                "in_flight_since_unix": 1700000040,
                "dispatched_at_unix": null,
                "attempt_count": 2
            }]
        }));

        let (code, out, err) = profile.invoke(&["--json", "channels", "list"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("supersecret"));
        assert!(!out.contains("SECRET_PATH_TOKEN"));
        assert!(!out.contains("leak123"));
        assert!(!out.contains("#frag"));
        let ch_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(ch_json["total"], 1);
        assert_eq!(
            ch_json["channels"][0]["outbound_url"],
            "https://hooks.example.com"
        );
        assert_eq!(ch_json["channels"][0]["sender_allowlist_count"], 1);

        assert_eq!(redact_outbound_url("javascript:alert(1)"), "[redacted-url]");
        assert_eq!(
            redact_outbound_url("file:///C:/Users/secret.txt"),
            "[redacted-url]"
        );

        let (code, out, err) = profile.invoke(&["--json", "channels", "webhooks"]);
        assert_eq!(code, 0, "{err}");
        let wh_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(wh_json["webhooks"][0]["hook_id"], "wh_1");

        let (code, out, err) = profile.invoke(&["--json", "channels", "replies"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("TOP_SECRET_REPLY_BODY_DO_NOT_LEAK"));
        assert!(!out.contains("TOP_SECRET_INFLIGHT_BODY_DO_NOT_LEAK"));
        let rep_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(rep_json["replies"][0]["id"], "rep_1");
        assert_eq!(rep_json["replies"][0]["status"], "approved");
        assert_eq!(rep_json["replies"][0]["attempt_count"], 0);
        assert!(rep_json["replies"][0].get("text").is_none());
        assert_eq!(rep_json["replies"][1]["id"], "rep_2");
        assert_eq!(rep_json["replies"][1]["status"], "in_flight");
        assert_eq!(rep_json["replies"][1]["in_flight_since_unix"], 1700000040);
        assert_eq!(rep_json["replies"][1]["attempt_count"], 2);
        assert!(rep_json["replies"][1].get("text").is_none());

        // Bad args -> exit 2
        assert_eq!(profile.invoke(&["channels"]).0, 2);
        assert_eq!(profile.invoke(&["channels", "delete"]).0, 2);
        assert_eq!(profile.invoke(&["channels", "list", "extra"]).0, 2);
    }

    #[cfg(windows)]
    #[test]
    fn channels_cli_rejects_hardlinked_channels_json() {
        let profile = TempProfile::new();
        profile.write_channels(&json!({
            "version": 1,
            "webhooks": [],
            "channels": [],
            "seen_deliveries": [],
            "pending_replies": []
        }));
        let original = profile.0.join(DATA_DIR_NAME).join(channels::CHANNELS_FILE);
        let alias = profile.0.join(DATA_DIR_NAME).join("channels-hardlink.json");
        if fs::hard_link(&original, &alias).is_ok() {
            let (code, out, err) = profile.invoke(&["--json", "channels", "list"]);
            assert_eq!(code, 1, "expected hardlink rejection, out={out}");
            assert!(out.is_empty());
            assert!(err.contains("하드링크"));
        }
    }
}
