//! Channels worker, browser settings, and workspace sessions route handlers
//! extracted from `crate::api`.

use super::{log_line, shell, unix_ms, Reply};
use crate::config;
use naru_browser::shell_core::CommandError;
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const MAX_ROUTED_INBOUND_NOTICES: usize = 64;

static CHANNELS_WORKER: Mutex<Option<naru_browser::channels_worker::ChannelsBackgroundWorker>> =
    Mutex::new(None);
static ROUTED_INBOUND_NOTICES: OnceLock<Mutex<std::collections::VecDeque<RoutedInboundNotice>>> =
    OnceLock::new();

struct HostRoutineTriggerExecutor;

impl naru_browser::channels_worker::RoutineTriggerExecutor for HostRoutineTriggerExecutor {
    fn execute_trigger(
        &self,
        plan: &naru_browser::channels::delivery::WebhookTriggerPlan,
    ) -> Result<(), String> {
        if plan.ceiling != naru_browser::channels::delivery::WebhookExecutionCeiling::enforced() {
            return Err("웹훅 실행 권한 상한 검증에 실패했습니다.".into());
        }
        let Some(shell_handle) = shell() else {
            return Err("셸 코어가 실행 중이 아닙니다.".into());
        };

        let cmd_bytes = serde_json::to_vec(&serde_json::json!({
            "type": "ai_routine_run_webhook",
            "id": plan.routine_id,
            "wrapped_payload": plan.wrapped_payload,
            "enforce_read_only_ceiling": true,
        }))
        .map_err(|_| "웹훅 루틴 실행 명령을 생성하지 못했습니다.".to_owned())?;
        match shell_handle.command(&cmd_bytes) {
            Ok(_) => {
                log_line(&format!(
                    "channels webhook trigger dispatched (hook_id={}, routine_id={}, event_id={})",
                    plan.hook_id, plan.routine_id, plan.event_id
                ));
                Ok(())
            }
            Err(CommandError::Rejected { message, .. }) => Err(
                naru_browser::device_service::channels_client::scrub_channel_error(&message),
            ),
            Err(CommandError::Closed) => Err("셸 코어가 종료 중입니다.".into()),
            Err(CommandError::BadCommand) => Err("웹훅 루틴 실행 명령 형식이 올바르지 않습니다.".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RoutedInboundNotice {
    pub(super) channel_id: String,
    pub(super) reply_id: String,
    pub(super) project_id: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) routed_at_unix: u64,
}

impl RoutedInboundNotice {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "channel_id": self.channel_id,
            "reply_id": self.reply_id,
            "project_id": self.project_id,
            "session_id": self.session_id,
            "routed_at_unix": self.routed_at_unix,
        })
    }
}

fn routed_notices_ring() -> &'static Mutex<std::collections::VecDeque<RoutedInboundNotice>> {
    ROUTED_INBOUND_NOTICES
        .get_or_init(|| Mutex::new(std::collections::VecDeque::with_capacity(MAX_ROUTED_INBOUND_NOTICES)))
}

pub(super) fn push_routed_inbound_notice(notice: RoutedInboundNotice) {
    let mut ring = routed_notices_ring().lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() >= MAX_ROUTED_INBOUND_NOTICES {
        ring.pop_front();
    }
    ring.push_back(notice);
}

pub(super) fn routed_inbound_notices_snapshot() -> Vec<serde_json::Value> {
    let ring = routed_notices_ring().lock().unwrap_or_else(|e| e.into_inner());
    ring.iter().rev().map(RoutedInboundNotice::to_json).collect()
}

struct HostChannelInboundRouter;

impl naru_browser::channels_worker::ChannelInboundRouter for HostChannelInboundRouter {
    fn on_inbound_routed(
        &self,
        notification: &naru_browser::channels_worker::RoutedInboundNotification,
    ) -> Result<(), String> {
        // Non-blocking routing observer: records channel/project/session routing metadata cleanly
        // without blocking the polling loop, exposing raw text, or bypassing human reply approval.
        let routed_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        push_routed_inbound_notice(RoutedInboundNotice {
            channel_id: notification.channel_id.clone(),
            reply_id: notification.reply_id.clone(),
            project_id: notification.project_id.clone(),
            session_id: notification.session_id.clone(),
            routed_at_unix,
        });
        log_line(&format!(
            "channels inbound routed (channel_id={}, reply_id={}, project_id={:?}, session_id={:?})",
            notification.channel_id,
            notification.reply_id,
            notification.project_id,
            notification.session_id
        ));
        Ok(())
    }
}

fn channels_worker_status() -> naru_browser::channels_worker::WorkerStatusSnapshot {
    let guard = CHANNELS_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(naru_browser::channels_worker::ChannelsBackgroundWorker::status)
        .unwrap_or_default()
}

pub(super) fn stop_channels_worker() {
    let worker = CHANNELS_WORKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(worker) = worker {
        worker.stop();
    }
}

pub(super) fn handle_channels_host_request(
    profile_dir: &std::path::Path,
    body: &[u8],
) -> Result<serde_json::Value, String> {
    use naru_browser::channels_worker::{
        ChannelsBackgroundWorker, ChannelsWorkerConfig, WorkerStatusSnapshot,
        MAX_BACKOFF_INTERVAL, MAX_EVENTS_PER_CYCLE, MAX_POLL_INTERVAL, MIN_POLL_INTERVAL,
    };

    if body.len() > 64 * 1024 {
        return Err("요청 본문이 허용 크기를 초과했습니다.".into());
    }
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let action = parsed
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("action"))
        .and_then(serde_json::Value::as_str);

    if matches!(
        action,
        Some("worker_status" | "worker_stop" | "worker_poll_now" | "worker_start")
    ) {
        let Some(obj) = parsed.as_ref().and_then(serde_json::Value::as_object) else {
            return Err("채널 워커 요청은 JSON 객체여야 합니다.".into());
        };
        let act = action.unwrap_or_default();
        if act != "worker_start" {
            if obj.keys().any(|k| k != "action") {
                return Err("채널 워커 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
            }
            return match act {
                "worker_status" => Ok(serde_json::json!({
                    "ok": true,
                    "workerStatus": channels_worker_status(),
                })),
                "worker_stop" => {
                    stop_channels_worker();
                    Ok(serde_json::json!({
                        "ok": true,
                        "workerStatus": WorkerStatusSnapshot::default(),
                    }))
                }
                "worker_poll_now" => {
                    let guard = CHANNELS_WORKER.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(worker) = guard.as_ref() else {
                        return Err("채널 백그라운드 워커가 실행 중이 아닙니다.".into());
                    };
                    worker.trigger_poll_now();
                    Ok(serde_json::json!({
                        "ok": true,
                        "workerStatus": worker.status(),
                    }))
                }
                _ => Err("지원되지 않는 채널 워커 동작입니다.".into()),
            };
        }

        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "action" | "poll_interval_secs" | "max_events_per_cycle"
            ) {
                return Err("채널 워커 시작 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
            }
        }
        let poll_interval = match obj.get("poll_interval_secs") {
            None => Duration::from_secs(30),
            Some(v) => {
                let Some(secs) = v.as_u64() else {
                    return Err("poll_interval_secs는 5~300초 범위의 정수여야 합니다.".into());
                };
                if secs < MIN_POLL_INTERVAL.as_secs() || secs > MAX_POLL_INTERVAL.as_secs() {
                    return Err("poll_interval_secs는 5~300초 범위의 정수여야 합니다.".into());
                }
                Duration::from_secs(secs)
            }
        };
        let max_events_per_cycle = match obj.get("max_events_per_cycle") {
            None => MAX_EVENTS_PER_CYCLE,
            Some(v) => {
                let Some(n) = v.as_u64() else {
                    return Err("max_events_per_cycle은 1~32 범위의 정수여야 합니다.".into());
                };
                if n == 0 || n > MAX_EVENTS_PER_CYCLE as u64 {
                    return Err("max_events_per_cycle은 1~32 범위의 정수여야 합니다.".into());
                }
                n as usize
            }
        };

        {
            let guard = CHANNELS_WORKER.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.as_ref() {
                return Ok(serde_json::json!({
                    "ok": true,
                    "workerStatus": existing.status(),
                }));
            }
        }

        let client =
            naru_browser::device_service::channels_client::open_device_client_from_profile(
                profile_dir,
            )?;
        let cfg = ChannelsWorkerConfig {
            profile_dir: profile_dir.to_path_buf(),
            poll_interval,
            max_backoff: MAX_BACKOFF_INTERVAL,
            max_events_per_cycle,
        };
        let mut guard = CHANNELS_WORKER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return Ok(serde_json::json!({
                "ok": true,
                "workerStatus": existing.status(),
            }));
        }
        let worker = ChannelsBackgroundWorker::start_with_router(
            cfg,
            Arc::new(client),
            Arc::new(HostRoutineTriggerExecutor),
            Arc::new(HostChannelInboundRouter),
        )?;
        let snapshot = worker.status();
        *guard = Some(worker);
        return Ok(serde_json::json!({
            "ok": true,
            "workerStatus": snapshot,
        }));
    }

    let mut reply = naru_browser::channels::handle_request(profile_dir, body)?;
    if action == Some("list") {
        if let Some(map) = reply.as_object_mut() {
            map.insert(
                "workerStatus".to_owned(),
                serde_json::to_value(channels_worker_status()).unwrap_or(serde_json::Value::Null),
            );
            map.insert(
                "routedNotices".to_owned(),
                serde_json::Value::Array(routed_inbound_notices_snapshot()),
            );
        }
    }
    Ok(reply)
}

fn browser_settings_response_json(
    settings: &naru_browser::browser_settings::BrowserSettings,
    warning: Option<String>,
) -> serde_json::Value {
    let builtin_bangs: Vec<naru_browser::browser_settings::BuiltinBangEntry> =
        naru_browser::browser_settings::builtin_bangs_catalog()
            .iter()
            .copied()
            .filter(|entry| !entry.is_alias)
            .collect();
    serde_json::json!({
        "ok": true,
        "searchEngine": settings.search_engine,
        "engines": naru_browser::browser_settings::engines(),
        "customEngines": settings.custom_engines,
        "builtinBangs": builtin_bangs,
        "warning": warning,
    })
}

pub(super) fn handle_browser_settings_host_request(
    profile_dir: &std::path::Path,
    method_get: bool,
    body: &[u8],
) -> Reply {
    use naru_browser::browser_settings::{load, mutate_profile_settings, CustomSearchEngine};

    if method_get {
        let (settings, warning) = load(profile_dir);
        return Reply::new(
            200,
            "OK",
            browser_settings_response_json(&settings, warning).to_string(),
        );
    }

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "검색 엔진 설정 JSON을 읽을 수 없습니다.");
    };
    let Some(obj) = parsed.as_object() else {
        return Reply::refused(400, "Bad Request", "요청 본문은 JSON 객체여야 합니다.");
    };
    let Some(action) = obj.get("action").and_then(serde_json::Value::as_str) else {
        return Reply::refused(400, "Bad Request", "유효한 action 필드가 필요합니다.");
    };

    let require_exact_keys = |expected: &[&str]| -> bool {
        obj.len() == expected.len() && expected.iter().all(|k| obj.contains_key(*k))
    };

    let mutate_result = match action {
        "set_search_engine" => {
            if !require_exact_keys(&["action", "id"]) {
                return Reply::refused(400, "Bad Request", "set_search_engine 요청 필드가 올바르지 않습니다.");
            }
            let Some(id) = obj.get("id").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "id는 문자열이어야 합니다.");
            };
            mutate_profile_settings(profile_dir, |s| s.apply_set_search_engine(id))
        }
        "upsert_custom_engine" => {
            if !require_exact_keys(&["action", "keyword", "name", "url_template"]) {
                return Reply::refused(400, "Bad Request", "upsert_custom_engine 요청 필드가 올바르지 않습니다.");
            }
            let (Some(keyword), Some(name), Some(url_template)) = (
                obj.get("keyword").and_then(serde_json::Value::as_str),
                obj.get("name").and_then(serde_json::Value::as_str),
                obj.get("url_template").and_then(serde_json::Value::as_str),
            ) else {
                return Reply::refused(400, "Bad Request", "keyword, name, url_template는 모두 문자열이어야 합니다.");
            };
            mutate_profile_settings(profile_dir, |s| {
                s.apply_upsert_custom_engine(CustomSearchEngine {
                    keyword: keyword.to_owned(),
                    name: name.to_owned(),
                    url_template: url_template.to_owned(),
                })
                .map(|_| ())
            })
        }
        "delete_custom_engine" => {
            if !require_exact_keys(&["action", "keyword"]) {
                return Reply::refused(400, "Bad Request", "delete_custom_engine 요청 필드가 올바르지 않습니다.");
            }
            let Some(keyword) = obj.get("keyword").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "keyword는 문자열이어야 합니다.");
            };
            mutate_profile_settings(profile_dir, |s| {
                s.apply_delete_custom_engine(keyword).map(|_| ())
            })
        }
        _ => {
            return Reply::refused(400, "Bad Request", "지원되지 않는 검색 엔진 설정 동작입니다.");
        }
    };

    match mutate_result {
        Ok((updated, _)) => {
            crate::frame::invalidate_browser_settings_cache();
            Reply::new(
                200,
                "OK",
                browser_settings_response_json(&updated, None).to_string(),
            )
        }
        Err(err) => Reply::refused(400, "Bad Request", &err),
    }
}

pub(super) fn handle_workspace_sessions_with<SnapFn, RestFn>(
    profile_dir: &std::path::Path,
    shell_origin: &str,
    method_get: bool,
    body: &[u8],
    snapshot_fn: SnapFn,
    restore_fn: RestFn,
) -> Reply
where
    SnapFn: FnOnce(&str) -> Result<naru_browser::workspace_sessions::WorkspaceSession, (i32, String)>,
    RestFn: FnOnce(
        naru_browser::workspace_sessions::WorkspaceSession,
        &str,
    ) -> Result<serde_json::Value, (i32, String)>,
{
    use naru_browser::workspace_sessions::{
        delete_session, get_session, list_summaries, rename_session, save_session,
    };

    if method_get {
        return match list_summaries(profile_dir, shell_origin) {
            Ok(sessions) => Reply::new(
                200,
                "OK",
                serde_json::json!({ "ok": true, "sessions": sessions }).to_string(),
            ),
            Err(err) => Reply::refused(500, "Internal Server Error", &err),
        };
    }

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "워크스페이스 세션 JSON을 읽을 수 없습니다.");
    };
    let Some(obj) = parsed.as_object() else {
        return Reply::refused(400, "Bad Request", "요청 본문은 JSON 객체여야 합니다.");
    };
    let Some(action) = obj.get("action").and_then(serde_json::Value::as_str) else {
        return Reply::refused(400, "Bad Request", "유효한 action 필드가 필요합니다.");
    };

    let require_exact_keys = |expected: &[&str]| -> bool {
        obj.len() == expected.len() && expected.iter().all(|k| obj.contains_key(*k))
    };
    let status_text_for = |code: i32| -> &'static str {
        match code {
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "Bad Request",
        }
    };
    let now_unix = (unix_ms() / 1000) as u64;

    match action {
        "save_current" => {
            if !require_exact_keys(&["action", "name"]) {
                return Reply::refused(400, "Bad Request", "save_current 요청 필드가 올바르지 않습니다.");
            }
            let Some(name) = obj.get("name").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "name은 문자열이어야 합니다.");
            };
            let draft = match snapshot_fn(name) {
                Ok(s) => s,
                Err((code, msg)) => return Reply::refused(code, status_text_for(code), &msg),
            };
            match save_session(profile_dir, shell_origin, draft, now_unix) {
                Ok((saved, sessions)) => Reply::new(
                    200,
                    "OK",
                    serde_json::json!({ "ok": true, "session": saved, "sessions": sessions })
                        .to_string(),
                ),
                Err(err) => Reply::refused(400, "Bad Request", &err),
            }
        }
        "restore" => {
            if !require_exact_keys(&["action", "id", "mode"]) {
                return Reply::refused(400, "Bad Request", "restore 요청 필드가 올바르지 않습니다.");
            }
            let (Some(id), Some(mode)) = (
                obj.get("id").and_then(serde_json::Value::as_str),
                obj.get("mode").and_then(serde_json::Value::as_str),
            ) else {
                return Reply::refused(400, "Bad Request", "id와 mode는 문자열이어야 합니다.");
            };
            if mode != "replace" && mode != "append" {
                return Reply::refused(400, "Bad Request", "mode는 replace 또는 append여야 합니다.");
            }
            let session = match get_session(profile_dir, shell_origin, id) {
                Ok(s) => s,
                Err(err) => return Reply::refused(400, "Bad Request", &err),
            };
            match restore_fn(session, mode) {
                Ok(val) => Reply::new(200, "OK", val.to_string()),
                Err((code, msg)) => Reply::refused(code, status_text_for(code), &msg),
            }
        }
        "rename" => {
            if !require_exact_keys(&["action", "id", "name"]) {
                return Reply::refused(400, "Bad Request", "rename 요청 필드가 올바르지 않습니다.");
            }
            let (Some(id), Some(name)) = (
                obj.get("id").and_then(serde_json::Value::as_str),
                obj.get("name").and_then(serde_json::Value::as_str),
            ) else {
                return Reply::refused(400, "Bad Request", "id와 name은 문자열이어야 합니다.");
            };
            match rename_session(profile_dir, shell_origin, id, name, now_unix) {
                Ok(sessions) => Reply::new(
                    200,
                    "OK",
                    serde_json::json!({ "ok": true, "sessions": sessions }).to_string(),
                ),
                Err(err) => Reply::refused(400, "Bad Request", &err),
            }
        }
        "delete" => {
            if !require_exact_keys(&["action", "id"]) {
                return Reply::refused(400, "Bad Request", "delete 요청 필드가 올바르지 않습니다.");
            }
            let Some(id) = obj.get("id").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "id는 문자열이어야 합니다.");
            };
            match delete_session(profile_dir, shell_origin, id) {
                Ok(sessions) => Reply::new(
                    200,
                    "OK",
                    serde_json::json!({ "ok": true, "sessions": sessions }).to_string(),
                ),
                Err(err) => Reply::refused(400, "Bad Request", &err),
            }
        }
        _ => Reply::refused(400, "Bad Request", "지원되지 않는 워크스페이스 세션 동작입니다."),
    }
}

pub(super) fn handle_workspace_sessions_host_request(
    profile_dir: &std::path::Path,
    browser_id: i32,
    method_get: bool,
    body: &[u8],
) -> Reply {
    if !crate::frame::is_normal_workspace_browser(browser_id) {
        return Reply::refused(
            403,
            "Forbidden",
            "비공개 창 또는 앱 창에서는 워크스페이스 세션을 사용할 수 없습니다.",
        );
    }
    let origin = config::shell_origin();
    handle_workspace_sessions_with(
        profile_dir,
        &origin,
        method_get,
        body,
        |name| crate::frame::snapshot_workspace_session_for_caller(browser_id, name),
        |session, mode| crate::frame::restore_workspace_session_for_caller(browser_id, session, mode),
    )
}
