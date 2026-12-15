//! Rust internal API served to the built-in extension at https://naru-api.localhost/.
//!
//! Requests are answered inside the browser process by a CefResourceRequestHandler;
//! nothing listens on a socket. A request is accepted only when the initiator origin
//! Chromium reports (`request_initiator`) equals the built-in extension's origin.
//! (The `Origin` request header is not yet set where CEF intercepts the request.)
//!
//! Routes (docs/CEF_C1_SHELL.md):
//!   GET  /v1/ping            host identity
//!   POST /v1/ready           the service worker started
//!   POST /v1/command         one AI shell command (JSON, at most 2 MiB)
//!   POST /v1/vault           names and native Vault actions, from Vault only
//!   POST /v1/device          authorized requests from the device pages
//!   POST /v1/terminal        open a project terminal, from the terminal page only
//!   POST /v1/profiles        list, create, rename or open Naru profiles, from the
//!                            profile page only (`naru_browser::profile_family`)
//!   POST /v1/startup-settings
//!                            read or update the normal profile's Chromium
//!                            preferences from its startup settings tab only
//!   POST /v1/default-apps    open the Windows default-apps settings page (the
//!                            fixed `{"action":"open"}`), from settings only
//!   POST /v1/project-document-preview
//!                            text of a docx/pptx/xlsx/hwpx file (same body and
//!                            `X-Naru-File-Name` as attach-file, at most 32 MiB),
//!                            answered `{"ok":true,"text":..}` (at most 256 KiB);
//!                            from the settings page of a normal profile only;
//!                            nothing is attached or kept
//!   POST /v1/attach-file     one file to attach to the next message: the body
//!                            is the file (at most 32 MiB), `X-Naru-File-Name`
//!                            its percent-encoded name, `Content-Type` its
//!                            MIME type, `X-Naru-Pasted-Text: 1` when it is a
//!                            long text the user pasted. For a conversation of
//!                            the new agent runtime the answer describes the
//!                            file (`attachment`, docs/CEF_R5_CONTEXT.md 9.1);
//!                            one of the old structure takes 8 MiB and puts
//!                            the file into `ai.context` (docs/CEF_C11_FILES.md)
//!   GET  /v1/state?since=N   AI state; waits up to 25 s while revision == N
//!   GET  /v1/session-file?conversation=<id>&path=<relative path>
//!                            a file of the session folder of a conversation
//!                            of the new agent runtime, below `artifacts/`,
//!                            `tmp/` or `attachments/` (at most 16 MiB). An
//!                            image is answered as `image/*`; anything else
//!                            as a download (docs/CEF_R2_AGENT_RUNTIME.md 8.2).
//!                            With `&format=pdf-text` ("PDF 본문 미리보기"):
//!                            only a plain `.pdf` below `artifacts/` of the
//!                            conversation on the screen, answered as JSON
//!                            with its extracted text (at most 64 KiB)
//!   GET  /v1/import[?peek=1] one-time 0.8 import: the job (claimed by this
//!                            call) or, with peek, only the summary
//!   POST /v1/import/result   what the extension created (docs/CEF_C3_MIGRATION.md)
//!
//! `/v1/command`, `/v1/attach-file` and `/v1/state` are answered by
//! `naru_browser::shell_core` on its own thread. `ResourceHandler::open`
//! returns with `handle_request = 0`
//! and the stored CEF callback is continued when the answer exists, so no CEF
//! thread waits for the shell core. `/v1/session-file` reads the disk on a
//! thread of its own and continues the callback the same way.

use crate::config;
use cef::*;
use naru_browser::file_attach::{MAX_STAGED_BYTES, STAGED_TOO_LARGE};
use naru_browser::import_v08::{self, HttpReply, StageOutcome};
use naru_browser::shell_core::{
    CommandDone, CommandError, DocumentPreview, DocumentPreviewError, PdfPreview, PdfPreviewError,
    SessionFile, SessionFileError,
    ShellCore, ShellHandle, StateSnapshot, MAX_COMMAND_BYTES, MAX_SESSION_FILE_BYTES,
};
use std::{
    io::Write,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod channel_routes;
mod feature_routes;
mod settings_routes;
pub(crate) use feature_routes::SHORTCUTS_LOCK;
pub(crate) use feature_routes::{parse_extension_shortcut_chord, extension_reserved_chords_for_profile};
use channel_routes::{
    handle_browser_settings_host_request, handle_channels_host_request,
    handle_workspace_sessions_host_request, stop_channels_worker,
};
#[cfg(test)]
use channel_routes::{
    handle_workspace_sessions_with, push_routed_inbound_notice, routed_inbound_notices_snapshot,
    RoutedInboundNotice, MAX_ROUTED_INBOUND_NOTICES,
};
use feature_routes::{
    handle_audible_sync_host_request, handle_reader_mode_host_request,
    handle_research_compare_host_request, handle_selection_prompt_host_request,
    handle_shortcuts_host_request,
};
#[cfg(test)]
use feature_routes::{
    frame_reserved_chords, parse_reader_mode_action,
};

/// Longest time one `/v1/state` request is held open.
const STATE_WAIT: Duration = Duration::from_secs(25);
/// `/v1/state` requests that may be held open at the same time.
const MAX_STATE_WAITERS: usize = 32;
/// The upload route; its body has its own limit (`MAX_STAGED_BYTES`, the
/// larger of the two the shell core knows: which one counts is decided
/// there, by the conversation the file is for).
const ATTACH_FILE_PATH: &str = "/v1/attach-file";
const SESSION_ARTIFACT_PATH: &str = "/v1/session-artifact";
/// The route of the files of a session; its query names a file and is not
/// logged.
const SESSION_FILE_PATH: &str = "/v1/session-file";
const VAULT_PATH: &str = "/v1/vault";
const DEVICE_PATH: &str = "/v1/device";
const REMOTE_EXECUTOR_PATH: &str = "/v1/remote-executor";
const TERMINAL_PATH: &str = "/v1/terminal";
const PROFILES_PATH: &str = "/v1/profiles";
const DEFAULT_APPS_PATH: &str = "/v1/default-apps";
const BOOKMARK_SOURCES_PATH: &str = "/v1/bookmark-sources";
const HISTORY_SOURCES_PATH: &str = "/v1/history-sources";
const BROWSER_IMPORT_PATH: &str = "/v1/browser-import";
const USAGE_REPORT_PATH: &str = "/v1/usage-report";
const DURABLE_DOWNLOADS_PATH: &str = "/v1/durable-downloads";
const BOOKMARK_OUTBOX_PATH: &str = "/v1/bookmark-outbox";
const SAVED_SYNC_PATH: &str = "/v1/saved-sync";
const ACTIVITY_SETTINGS: &str = "/v1/context-activity";
const ACTIVITY_WORKER: &str = "/v1/context-activity-worker";
const ACTIVITY_DIGEST_PATH: &str = "/v1/activity-digest";
const MAX_ACTIVITY_DIGEST_BODY_BYTES: usize = 8 * 1024;
const AUTO_SYNC_PATH: &str = "/v1/auto-sync";
const STARTUP_PAGES_PATH: &str = "/v1/startup-pages";
const STARTUP_SETTINGS_PATH: &str = "/v1/startup-settings";
const STARTUP_SETTINGS_REFUSED: &str = "일반 나루 창에서 시작 설정 화면을 다시 열어 주세요.";
/// Text of a project reference document, for the settings page only. The
/// file is read and dropped: nothing is staged, attached or stored.
const PROJECT_DOCUMENT_PREVIEW_PATH: &str = "/v1/project-document-preview";
const UPDATE_CHECK_PATH: &str = "/v1/update-check";
const DIAGNOSTICS_PATH: &str = "/v1/diagnostics";
const CHANNELS_PATH: &str = "/v1/channels";
const SHORTCUTS_PATH: &str = "/v1/shortcuts";
const PAYMENT_POLICY_PATH: &str = "/v1/payment-policy";
const PAGE_TRANSLATE_PATH: &str = "/v1/page-translate";
const EXTENSIONS_PATH: &str = "/v1/extensions";
const MEDIA_PREFS_PATH: &str = "/v1/media-prefs";
const TAB_SLEEP_PATH: &str = "/v1/tab-sleep";
const MEMORY_STATS_PATH: &str = "/v1/memory-stats";
const ADBLOCK_PATH: &str = "/v1/adblock";
const BROWSER_SETTINGS_PATH: &str = "/v1/browser-settings";
const SETTINGS_CONTROLS_PATH: &str = "/v1/settings-controls";
const NEWTAB_SEARCH_PATH: &str = "/v1/newtab-search";
pub const NEWTAB_NAVIGATE_PATH: &str = "/v1/newtab-navigate";
const MINI_POPUP_OPEN_PATH: &str = "/v1/mini-popup-open";
const WORKSPACE_SESSIONS_PATH: &str = "/v1/workspace-sessions";
const READER_MODE_PATH: &str = "/v1/reader-mode";
const RESEARCH_COMPARE_PATH: &str = "/v1/research-compare";
const FRAME_PATH: &str = "/v1/frame";
const FRAME_SUGGEST_PATH: &str = "/v1/frame-suggest";
const AUDIBLE_SYNC_PATH: &str = "/v1/audible-sync";
const SELECTION_PROMPT_PATH: &str = "/v1/selection-prompt";
const MAX_RESEARCH_COMPARE_BODY_BYTES: usize = 1024 * 1024;
const MAX_FRAME_WAITERS: usize = 16;
const DEFAULT_FRAME_WAIT_MS: u64 = 10_000;
const MAX_FRAME_WAIT_MS: u64 = 15_000;
/// Longest text (UTF-8 bytes) this route returns.
const PROJECT_DOCUMENT_TEXT_LIMIT: usize = 256 * 1024;
const UPLOAD_UNREADABLE: &str = "파일 내용을 받지 못했습니다. 다시 시도해 주세요.";

static ACTIVITY: Mutex<Option<Arc<naru_browser::context_activity::Service>>> = Mutex::new(None);
static SHELL: Mutex<Option<Arc<ShellHandle>>> = Mutex::new(None);
static CLI_CONTROL: Mutex<Option<naru_browser::profile_control::ControlServer>> = Mutex::new(None);
type VaultAutoLockHandle = (Arc<(Mutex<bool>, Condvar)>, std::thread::JoinHandle<()>);
static VAULT_AUTO_LOCK_WORKER: Mutex<Option<VaultAutoLockHandle>> = Mutex::new(None);
static OS_SESSION_GUARD: Mutex<Option<crate::os_session::OsSessionGuard>> = Mutex::new(None);
static UPDATE_CHECK_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static DIAGNOSTICS_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static STATE_WAITERS: AtomicUsize = AtomicUsize::new(0);
static FRAME_WAITERS: AtomicUsize = AtomicUsize::new(0);
const VAULT_AUTO_LOCK_TICK: Duration = Duration::from_secs(60);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Prepares the import of the 0.8 profile named by `--naru-import-from`.
/// Synchronous and before the shell core starts: the copied AI workspace is
/// what the core then loads. Does nothing once `naru/import/state.json` exists.
pub fn stage_import() {
    let config = config::get();
    let Some(source) = &config.import_from else {
        return;
    };
    let started = Instant::now();
    let line = match import_v08::stage(source, &config.profile_dir) {
        Ok(StageOutcome::Existing(state)) => {
            format!("import: nothing to do, state is {}", state.status.as_str())
        }
        Ok(StageOutcome::Staged(state)) => format!(
            "import: staged from {} tabs={} groups={} bookmarks={} history={} \
             skipped(tabs={} bookmarks={} history={}) conversations={} workspace={:?} \
             openai={:?} claude={:?} runs={} archives={} warnings={}",
            source.display(),
            state.staged.tabs,
            state.staged.groups,
            state.staged.bookmarks,
            state.staged.history,
            state.skipped.tabs,
            state.skipped.bookmarks,
            state.skipped.history,
            state.ai.conversations,
            state.ai.workspace,
            state.ai.openai_account,
            state.ai.claude_credentials,
            state.ai.runs_copied,
            state.archives.len(),
            state.warnings.len()
        ),
        Ok(StageOutcome::Refused(state)) => format!(
            "import: refused {}: {}",
            source.display(),
            state.reason.unwrap_or_default()
        ),
        Err(error) => format!("import: not prepared: {error}"),
    };
    config::host_log(&format!("{line} ({} ms)", started.elapsed().as_millis()));
}

fn control_profile(
    handle: &ShellHandle, profile: &std::path::Path,
    action: naru_browser::profile_control::ControlAction, id: &str,
) -> Result<(), String> {
    use naru_browser::profile_control::ControlAction;
    let command = match &action {
        ControlAction::Stop => serde_json::json!({"type":"ai_stop_conversation","id":id}),
        ControlAction::SendMessage { text } => {
            handle.prepare_session_message(id, naru_browser::profile_control::SESSION_MESSAGE_STATUS_WAIT)?;
            serde_json::json!({"type":"ai_session_send_message","conversation_id":id,"text":text})
        }
        ControlAction::Archive | ControlAction::Restore => serde_json::json!({
            "type":"ai_archive_conversation","id":id,"archived":matches!(&action, ControlAction::Archive),"ordinary_only":true
        }),
        ControlAction::Delete => serde_json::json!({"type":"ai_delete_conversation","id":id,"ordinary_only":true}),
        ControlAction::QueueEdit { timestamp, text } => serde_json::json!({
            "type":"ai_session_queue_update","conversation_id":id,"timestamp":timestamp,"text":text,"ordinary_only":true
        }),
        ControlAction::QueueRemove { timestamp } => serde_json::json!({
            "type":"ai_session_queue_remove","conversation_id":id,"timestamp":timestamp,"ordinary_only":true
        }),
        ControlAction::QueueSendNow { timestamp } => serde_json::json!({
            "type":"ai_session_queue_send_now","conversation_id":id,"timestamp":timestamp,"ordinary_only":true
        }),
        ControlAction::QueueMove { timestamp, before_timestamp } => serde_json::json!({
            "type":"ai_session_queue_move","conversation_id":id,"timestamp":timestamp,"before_timestamp":before_timestamp,"ordinary_only":true
        }),
        ControlAction::RoutinePause | ControlAction::RoutineResume => serde_json::json!({
            "type":"ai_routine_pause","id":id,"paused":matches!(&action, ControlAction::RoutinePause),
            "require_saved":true
        }),
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    handle.command_with_outcome(command.to_string().as_bytes(), move |result| { let _ = send.send(result); });
    let done = receive.recv().unwrap_or(Err(CommandError::Closed)).map_err(|error| match error {
        CommandError::Rejected { message, .. } => message,
        CommandError::Closed => "나루 브라우저가 종료 중입니다.".to_owned(),
        CommandError::BadCommand => "프로필 관리 요청을 처리하지 못했습니다.".to_owned(),
    })?;
    if matches!(action, ControlAction::Delete) {
        wait_for_session_cleanup(profile, done.fields.as_deref())?;
    }
    Ok(())
}

// A running worker can release its session directory shortly after the workspace is saved.
// Wait on the CLI request thread so the core can continue processing worker events.
fn wait_for_session_cleanup(profile: &std::path::Path, fields: Option<&str>) -> Result<(), String> {
    use naru_browser::agent_rt::session;
    const UNCONFIRMED: &str = "대화는 목록에서 삭제됐지만 세션 폴더 정리가 끝났는지 확인할 수 없습니다.";
    let result: serde_json::Value = serde_json::from_str(fields.ok_or(UNCONFIRMED)?).map_err(|_| UNCONFIRMED)?;
    let folders = result["cleanup_folders"].as_array().ok_or(UNCONFIRMED)?;
    let root = profile.join(naru_browser::shell_core::DATA_DIR_NAME).join("ai").join(session::SESSIONS_DIR);
    let mut pending = Vec::with_capacity(folders.len());
    for folder in folders {
        let name = folder.as_str().filter(|name| session::id_of_folder(name).is_some()).ok_or(UNCONFIRMED)?;
        pending.push(root.join(name));
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Some(path) = pending.last() {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => { pending.pop(); }
            Ok(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            _ => return Err(UNCONFIRMED.into()),
        }
    }
    Ok(())
}

pub fn register() {
    let config = config::get();
    match ShellCore::start(&config.profile_dir) {
        Ok(handle) => {
            // The engine of the new agent runtime (the `repl` tool).
            handle.attach_browser_engine(crate::rt_engine::engine());
            let handle = Arc::new(handle);
            *SHELL.lock().unwrap_or_else(|error| error.into_inner()) = Some(Arc::clone(&handle));
            let legacy_handle = Arc::clone(&handle);
            let dev_handle = Arc::clone(&handle);
            let profile_dir = config.profile_dir.clone();
            match naru_browser::profile_control::serve_with_dev(
                &config.profile_dir,
                move |action, id| control_profile(&legacy_handle, &profile_dir, action, id),
                move |command, id| dev_handle.dev_control(command, id),
            ) {
                Ok(server) => *CLI_CONTROL.lock().unwrap_or_else(|error| error.into_inner()) = Some(server),
                Err(error) => log_line(&format!("profile control listener: {error}")),
            }
            *ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()) = Some(naru_browser::context_activity::open(&config.profile_dir));
            naru_browser::bookmark_outbox::start(&config.profile_dir);
            start_vault_auto_lock_worker();
            start_os_session_guard();
            log_line("shell core started (browser runtime engine attached)");
        }
        Err(error) => log_line(&format!("shell core did not start: {error}")),
    }
    let mut factory = ApiFactory::new();
    let ok = register_scheme_handler_factory(
        Some(&CefString::from("https")),
        Some(&CefString::from(config::API_HOST)),
        Some(&mut factory),
    );
    log_line(&format!("register_scheme_handler_factory https://{} -> {ok}", config::API_HOST));
}

fn start_vault_auto_lock_worker() {
    let mut guard = VAULT_AUTO_LOCK_WORKER
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return;
    }
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_signal = Arc::clone(&signal);
    if let Ok(handle) = std::thread::Builder::new()
        .name("naru-vault-autolock".into())
        .spawn(move || {
            let (lock, cvar) = &*worker_signal;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*stopped {
                let (next, _) = cvar
                    .wait_timeout(stopped, VAULT_AUTO_LOCK_TICK)
                    .unwrap_or_else(|e| e.into_inner());
                stopped = next;
                if *stopped {
                    break;
                }
                naru_browser::shell_core::vault::tick_auto_lock(Instant::now());
            }
        })
    {
        *guard = Some((signal, handle));
    }
}

fn stop_vault_auto_lock_worker() {
    let worker = VAULT_AUTO_LOCK_WORKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some((signal, handle)) = worker {
        let (lock, cvar) = &*signal;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
        let _ = handle.join();
    }
}

fn start_os_session_guard() {
    let mut guard = OS_SESSION_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return;
    }
    match crate::os_session::OsSessionGuard::start(|| {
        naru_browser::shell_core::vault::lock_now();
    }) {
        Ok(session_guard) => {
            log_line(&format!(
                "os_session guard started (wts_registered={})",
                session_guard.wts_registered()
            ));
            *guard = Some(session_guard);
        }
        Err(err) => {
            log_line(&format!("os_session guard did not start: {err}"));
        }
    }
}

fn stop_os_session_guard() {
    if let Some(mut session_guard) = OS_SESSION_GUARD.lock().unwrap_or_else(|e| e.into_inner()).take() {
        session_guard.stop();
    }
}

/// Cancels a running AI request, saves the workspace, answers every held
/// `/v1/state` request and joins the shell core thread. Called once the
/// message loop has ended, before CEF shuts down.
pub fn shutdown() {
    crate::shortcuts::stop_hotkey();
    stop_channels_worker();
    stop_os_session_guard();
    stop_vault_auto_lock_worker();
    naru_browser::shell_core::vault::lock_now();
    drop(ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()).take());
    drop(CLI_CONTROL.lock().unwrap_or_else(|error| error.into_inner()).take());
    let shell = SHELL.lock().unwrap_or_else(|error| error.into_inner()).take();
    if let Some(shell) = shell {
        shell.shutdown();
        log_line(&format!(
            "shell core stopped (state waits still held: {})",
            STATE_WAITERS.load(Ordering::SeqCst)
        ));
    }
}

fn activity_request(body: &[u8], worker: bool) -> Result<serde_json::Value, String> {
    let service = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()).clone()
        .ok_or("상황 인식 서비스를 시작하지 못했습니다.")?;
    let mut view = if worker { service.worker(body)? } else { service.settings(body)? };
    view["ok"] = true.into();
    Ok(view)
}

fn activity_digest_request(body: &[u8]) -> Result<serde_json::Value, String> {
    use naru_browser::context_activity::ocr_summary::MAX_DIGEST_ITEMS;

    if body.len() > MAX_ACTIVITY_DIGEST_BODY_BYTES {
        return Err("활동 요약 요청 크기가 허용 한도를 넘었습니다.".into());
    }
    let val: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| "활동 요약 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
    let Some(obj) = val.as_object() else {
        return Err("활동 요약 요청은 JSON 객체여야 합니다.".into());
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "action" | "include_ocr" | "max_items" | "excluded_origins"
        ) {
            return Err("활동 요약 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
        }
    }
    if obj.get("action").and_then(serde_json::Value::as_str) != Some("build_digest") {
        return Err("지원되지 않는 활동 요약 작업입니다.".into());
    }

    let include_ocr = match obj.get("include_ocr") {
        None => false,
        Some(serde_json::Value::Bool(v)) => *v,
        _ => return Err("include_ocr 값은 불리언이어야 합니다.".into()),
    };

    let max_items = match obj.get("max_items") {
        None => MAX_DIGEST_ITEMS,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err("max_items는 1~32 범위의 정수여야 합니다.".into());
            };
            if n == 0 || n > MAX_DIGEST_ITEMS as u64 {
                return Err("max_items는 1~32 범위의 정수여야 합니다.".into());
            }
            n as usize
        }
    };

    let mut excluded_origins = Vec::new();
    if let Some(raw_arr) = obj.get("excluded_origins") {
        let Some(arr) = raw_arr.as_array() else {
            return Err("excluded_origins는 문자열 배열이어야 합니다.".into());
        };
        if arr.len() > 64 {
            return Err("excluded_origins는 최대 64개까지 지정할 수 있습니다.".into());
        }
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err("excluded_origins 항목은 문자열이어야 합니다.".into());
            };
            if s.len() > 512
                || s.chars()
                    .any(|ch| ch.is_control() || crate::autofill_inject::is_bidi_or_format_char(ch))
            {
                return Err("excluded_origins 항목 형식이 올바르지 않습니다.".into());
            }
            excluded_origins.push(s.to_owned());
        }
    }

    let service = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("상황 인식 서비스를 시작하지 못했습니다.")?;
    let digest = service.build_digest(include_ocr, max_items, &excluded_origins);
    Ok(serde_json::json!({
        "ok": true,
        "digest": digest,
    }))
}

fn shell() -> Option<Arc<ShellHandle>> {
    SHELL.lock().unwrap_or_else(|error| error.into_inner()).clone()
}

fn log_line(line: &str) {
    let path = config::get().profile_dir.join("naru-api.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        // One write per line: requests are logged from several threads.
        let _ = file.write_all(format!("{} {line}\n", unix_ms()).as_bytes());
    }
}

/// Long-poll bookkeeping is logged in debug builds (and with NARU_CEF_TRACE):
/// a page polls continuously, so release builds stay quiet.
fn log_wait(line: &str) {
    if cfg!(debug_assertions) || std::env::var_os("NARU_CEF_TRACE").is_some() {
        log_line(line);
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Why a request body was not read.
#[derive(Clone, Copy)]
enum BodyFault {
    /// Larger than the limit of its route; reading stopped there.
    TooLarge,
    /// Chromium did not hand the bytes over: the body is a file or a blob
    /// that was not read into memory by the page.
    Unreadable,
}

/// The request body of at most `limit` bytes. Nothing beyond the limit is
/// copied.
fn read_body(request: &Request, limit: usize) -> Result<Vec<u8>, BodyFault> {
    let Some(post_data) = request.post_data() else {
        return Ok(Vec::new());
    };
    if post_data.has_excluded_elements() != 0 {
        return Err(BodyFault::Unreadable);
    }
    let mut elements: Vec<Option<PostDataElement>> = vec![None; post_data.element_count()];
    post_data.elements(Some(&mut elements));
    let mut body = Vec::new();
    for element in elements {
        let element = element.ok_or(BodyFault::Unreadable)?;
        // A file element names a path; nothing is ever opened by a request.
        if element.get_type() == PostdataelementType::FILE {
            return Err(BodyFault::Unreadable);
        }
        let count = element.bytes_count();
        if count == 0 {
            continue;
        }
        let start = body.len();
        if count > limit - start {
            return Err(BodyFault::TooLarge);
        }
        body.resize(start + count, 0);
        if element.bytes(count, body[start..].as_mut_ptr()) != count {
            return Err(BodyFault::Unreadable);
        }
    }
    Ok(body)
}

/// The value of a request header, or an empty string.
fn header(request: &Request, name: &str) -> String {
    CefString::from(&request.header_by_name(Some(&CefString::from(name)))).to_string()
}

/// `(path, query)` of an absolute URL, without the fragment.
fn path_and_query(url: &str) -> (&str, &str) {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let rest = rest.split('#').next().unwrap_or("");
    let target = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    target.split_once('?').unwrap_or((target, ""))
}

/// `since` of `/v1/state?since=N`. Missing or unreadable means 0: answer at once.
fn since_of(query: &str) -> u64 {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("since="))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// `%XX` sequences decoded; `None` when one is malformed or the result is
/// not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text
                .get(at + 1..at + 3)
                .filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The decoded value of `name` in a query string.
fn query_value(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .and_then(|(_, value)| percent_decode(value))
}

/// The bytes of a file answer of `/v1/session-file`.
struct FileBody {
    bytes: Vec<u8>,
    mime: &'static str,
    /// The file name of a download; `None` for an image, which a page shows.
    download: Option<String>,
}

struct Reply {
    status: i32,
    status_text: &'static str,
    body: Arc<str>,
    /// Set for a file answer; `body` is empty then.
    file: Option<FileBody>,
    allow_origin: bool,
}

impl Reply {
    fn new(status: i32, status_text: &'static str, body: impl Into<Arc<str>>) -> Self {
        Self {
            status,
            status_text,
            body: body.into(),
            file: None,
            allow_origin: true,
        }
    }

    /// What is sent as the body.
    fn bytes(&self) -> &[u8] {
        match &self.file {
            Some(file) => &file.bytes,
            None => self.body.as_bytes(),
        }
    }

    /// An image is answered as what it is; every other file only as a
    /// download, so nothing a session wrote is ever rendered by this origin.
    fn session_file(result: Result<SessionFile, SessionFileError>) -> Self {
        match result {
            Ok(file) => Self {
                file: Some(FileBody {
                    mime: file.image_mime.unwrap_or("application/octet-stream"),
                    download: file.image_mime.is_none().then_some(file.name),
                    bytes: file.bytes,
                }),
                ..Self::new(200, "OK", "")
            },
            Err(SessionFileError::NotFound) => Self::error(404, "Not Found", "not_found"),
            Err(SessionFileError::TooLarge) => {
                Self::error(413, "Payload Too Large", "file_too_large")
            }
        }
    }

    /// The `format=pdf-text` answer: JSON, never the file. Why there is no
    /// text is a code the page turns into a Korean sentence.
    fn pdf_preview(result: Result<PdfPreview, PdfPreviewError>) -> Self {
        match result {
            Ok(preview) => Self::new(200, "OK", preview.to_json()),
            Err(PdfPreviewError::NotFound) => Self::error(404, "Not Found", "not_found"),
            Err(PdfPreviewError::TooLarge) => {
                Self::error(413, "Payload Too Large", "file_too_large")
            }
            Err(PdfPreviewError::Busy) => Self::error(429, "Too Many Requests", "pdf_busy"),
            Err(error) => Self::error(200, "OK", error.code()),
        }
    }

    fn document_preview(result: Result<DocumentPreview, DocumentPreviewError>) -> Self {
        match result {
            Ok(preview) => Self::new(200, "OK", preview.to_json()),
            Err(error) => {
                let (status, reason) = match error {
                    DocumentPreviewError::NotFound => (404, "Not Found"),
                    DocumentPreviewError::TooLarge => (413, "Payload Too Large"),
                    DocumentPreviewError::Busy => (429, "Too Many Requests"),
                    _ => (200, "OK"),
                };
                Self::error(status, reason, error.code())
            }
        }
    }

    fn error(status: i32, status_text: &'static str, code: &str) -> Self {
        Self::new(status, status_text, format!(r#"{{"ok":false,"error":"{code}"}}"#))
    }

    /// An upload that never reached the shell core, with the text to show.
    fn refused(status: i32, status_text: &'static str, message: &str) -> Self {
        Self::new(status, status_text, format!(r#"{{"ok":false,"error":{}}}"#, json_string(message)))
    }

    fn unavailable() -> Self {
        Self::error(503, "Service Unavailable", "shell_core_unavailable")
    }

    fn startup_settings_unavailable() -> Self {
        Self::refused(503, "Service Unavailable", "시작 설정에 연결하지 못했습니다. 화면을 다시 열어 주세요.")
    }

    fn command(result: Result<CommandDone, CommandError>) -> Self {
        match result {
            // `ok` and `revision`, then what the command itself reports:
            // `ai_send` says whether the message was put into the queue
            // (docs/CEF_C10_QUEUE.md), the `ai_mcp_*` commands add fields
            // of their own (Naru runtime specification).
            Ok(done) => Self::new(200, "OK", done.to_json()),
            Err(CommandError::Rejected { message, revision }) => Self::new(
                200,
                "OK",
                format!(
                    r#"{{"ok":false,"error":{},"revision":{revision}}}"#,
                    json_string(&message)
                ),
            ),
            Err(CommandError::BadCommand) => Self::error(400, "Bad Request", "bad_command"),
            Err(CommandError::Closed) => Self::unavailable(),
        }
    }

    fn local_action(result: Result<serde_json::Value, String>) -> Self {
        match result {
            Ok(body) => Self::new(200, "OK", body.to_string()),
            Err(error) => Self::refused(200, "OK", &error),
        }
    }

    fn state(snapshot: StateSnapshot) -> Self {
        Self::new(200, "OK", snapshot.json)
    }

    fn import(reply: HttpReply) -> Self {
        let status_text = match reply.status {
            200 => "OK",
            400 => "Bad Request",
            409 => "Conflict",
            _ => "Internal Server Error",
        };
        Self::new(i32::from(reply.status), status_text, reply.body)
    }
}

enum SessionFormat {
    Original,
    TextPreview,
    PdfText,
    DocumentText,
}

/// What `ResourceHandler::open` has to do for one request.
enum Plan {
    Ready(Reply),
    Command(Vec<u8>),
    CheckedRegionCommand { browser_id: Option<i32>, target_id: Option<String>, body: Vec<u8> },
    Vault { browser_id: i32, body: Vec<u8> },
    Profiles { browser_id: i32, body: Vec<u8> },
    StartupSettings { browser_id: i32, frame_id: String, request: crate::startup::SettingsRequest },
    DefaultApps { browser_id: i32, body: Vec<u8> },
    UpdateCheck { browser_id: i32, body: Vec<u8> },
    Diagnostics { browser_id: i32, body: Vec<u8> },
    Channels { browser_id: i32, body: Vec<u8> },
    Extensions { browser_id: i32, body: Vec<u8> },
    MediaPrefs { browser_id: i32, body: Vec<u8> },
    TabSleep { browser_id: i32, body: Vec<u8> },
    MemoryStats { browser_id: i32, method_get: bool, body: Vec<u8> },
    Adblock { browser_id: i32, body: Vec<u8> },
    BrowserSettings { browser_id: i32, method_get: bool, body: Vec<u8> },
    SettingsControl { browser_id: i32, frame_id: String, request: settings_routes::Action },
    OpenMiniPopup,
    WorkspaceSessions { browser_id: i32, method_get: bool, body: Vec<u8> },
    ReaderMode { browser_id: i32, body: Vec<u8> },
    ResearchCompare { browser_id: i32, body: Vec<u8> },
    AudibleSync(Vec<u8>),
    SelectionPrompt { browser_id: i32, method_get: bool, body: Vec<u8> },
    FrameWait {
        browser_id: i32,
        is_chrome: bool,
        skip_vault: bool,
        since: u64,
        wait_ms: u64,
    },
    Shortcuts { browser_id: i32, method_get: bool, body: Vec<u8> },
    PaymentPolicy { browser_id: i32, body: Vec<u8> },
    PageTranslate { browser_id: i32, body: Vec<u8> },
    /// `POST /v1/project-document-preview`: the raw `X-Naru-File-Name` and the file.
    ProjectDocumentPreview { browser_id: i32, name: String, body: Vec<u8> },
    AddArtifact { browser_id: i32, conversation: String, path: String, name: String, body: Vec<u8> },
    ConversationShare { browser_id: i32, body: Vec<u8> },
    BookmarkSources { browser_id: i32, body: Vec<u8> },
    HistorySources { browser_id: i32, body: Vec<u8> },
    BrowserImport { browser_id: i32, body: Vec<u8> },
    UsageReport { browser_id: i32, body: Vec<u8> },
    DurableDownloads { browser_id: i32, body: Vec<u8> },
    BookmarkOutbox { browser_id: i32, body: Vec<u8> },
    SavedSync { browser_id: i32, body: Vec<u8> },
    AutoSync(Vec<u8>),
    ActivitySettings { browser_id: i32, body: Vec<u8> },
    ActivityWorker(Vec<u8>),
    ActivityDigest { browser_id: i32, body: Vec<u8> },
    Device { surface: &'static str, body: Vec<u8> },
    RemoteExecutor { browser_id: i32, body: Vec<u8> },
    /// `POST /v1/attach-file`: the name, type, provenance headers as they came,
    /// whether the file is a pasted text, caller browser id, and the file.
    AttachFile {
        name: String,
        content_type: String,
        pasted: bool,
        browser_id: Option<i32>,
        provenance: AttachmentProvenance,
        body: Vec<u8>,
    },
    State(u64),
    /// `GET /v1/session-file`: the conversation and the path relative to its
    /// session folder, with the requested representation.
    SessionFile {
        conversation: String,
        path: String,
        format: SessionFormat,
    },
    /// `GET /v1/import`; true = peek. Decided in `open`, so a request that is
    /// dropped before it is opened does not use up the job.
    Import(bool),
    ImportResult(Vec<u8>),
}

/// `peek=1` of `/v1/import?peek=1`.
fn peek_of(query: &str) -> bool {
    query.split('&').any(|pair| matches!(pair, "peek=1" | "peek=true"))
}

const SENSITIVE_IMAGE_BLOCKED: &str =
    "비공개 창, 보안 화면 또는 보호된 창에서 유래한 이미지는 첨부할 수 없습니다.";

#[derive(Clone, Default)]
struct AttachmentProvenance {
    source_url: Option<String>,
    source_vault: bool,
    source_tab_id: Option<i32>,
    upload_origin: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestrictedPage {
    Conversation,
    SidePanel,
    MiniChat,
    Vault,
    CloudSync,
    Activity,
    ConversationShare,
    RemoteTasks,
    DeviceManagement,
    Terminal,
    Profiles,
    DurableDownloads,
    UsageReport,
    BookmarkSources,
    HistorySources,
    BrowserImport,
    Settings,
    Startup,
    StartupSettings,
    Newtab,
    FrameChrome,
    Reader,
}

fn restricted_page(frame_url: &str, main_frame: bool) -> Option<RestrictedPage> {
    if !main_frame {
        return None;
    }
    match frame_url.strip_prefix(config::shell_origin().as_str())? {
        path if path.split('#').next() == Some("/conversation.html") => Some(RestrictedPage::Conversation),
        path if path.split(['?', '#']).next() == Some("/sidepanel.html") => Some(RestrictedPage::SidePanel),
        path if path.split(['?', '#']).next() == Some("/minichat.html") => Some(RestrictedPage::MiniChat),
        path if path.split('#').next() == Some("/vault.html") => Some(RestrictedPage::Vault),
        path if path.split(['?', '#']).next() == Some("/frame-shell.html") => Some(RestrictedPage::FrameChrome),
        path if path.split(['?', '#']).next() == Some("/reader.html") => Some(RestrictedPage::Reader),
        path if path.split('#').next() == Some("/conversation-share.html") => Some(RestrictedPage::ConversationShare),
        path if path.split('#').next() == Some("/cloud-sync.html") => Some(RestrictedPage::CloudSync),
        path if path.split('#').next() == Some("/context-activity.html") => Some(RestrictedPage::Activity),
        "/remote-tasks.html" => Some(RestrictedPage::RemoteTasks),
        "/device-management.html" => Some(RestrictedPage::DeviceManagement),
        "/terminal.html" => Some(RestrictedPage::Terminal),
        "/profiles.html" => Some(RestrictedPage::Profiles),
        "/bookmark-transfer.html" => Some(RestrictedPage::BookmarkSources),
        "/history-visits.html" | "/history-visits.html#hv-range-delete-title" => Some(RestrictedPage::HistorySources),
        "/browser-import.html" => Some(RestrictedPage::BrowserImport),
        "/usage-report.html" => Some(RestrictedPage::UsageReport),
        "/durable-downloads.html" => Some(RestrictedPage::DurableDownloads),
        "/startup.html" => Some(RestrictedPage::Startup),
        "/startup-settings.html" => Some(RestrictedPage::StartupSettings),
        path if path.split('#').next() == Some("/newtab.html") => Some(RestrictedPage::Newtab),
        path if path.split(['?', '#']).next() == Some("/settings.html") => Some(RestrictedPage::Settings),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct RequestContext<'a> {
    initiator: &'a str,
    without_frame: bool,
    page: Option<RestrictedPage>,
    browser_id: Option<i32>,
    document_frame_id: Option<&'a str>,
    is_off_the_record: bool,
}

// OTR allowlist audit (Low #8):
// - `/v1/popup-intent` (`crate::popups`) keeps only an in-memory 10-second TTL disposition queue
//   and writes nothing to disk or logs.
// - `/v1/agent-tab-group` (`crate::rt_engine`) updates only in-memory tab marker state in `rt.groups`
//   and never writes persistent profile storage.
fn is_off_the_record_allowed_route(path: &str) -> bool {
    matches!(
        path,
        "/v1/ping"
            | "/v1/ready"
            | STARTUP_PAGES_PATH
            | "/v1/popup-intent"
            | "/v1/agent-tab-group"
    )
}

impl RequestContext<'_> {
    fn allows(&self, path: &str) -> bool {
        match path {
            MINI_POPUP_OPEN_PATH => self.without_frame && self.browser_id.is_none() && !self.is_off_the_record,
            SETTINGS_CONTROLS_PATH | NEWTAB_SEARCH_PATH | NEWTAB_NAVIGATE_PATH => {
                let page = if path == SETTINGS_CONTROLS_PATH { RestrictedPage::Settings } else { RestrictedPage::Newtab };
                !self.without_frame && !self.is_off_the_record && self.page == Some(page)
                    && self.browser_id.is_some_and(|id| id > 0)
                    && self.document_frame_id.is_some_and(|id| !id.is_empty())
            }
            ATTACH_FILE_PATH => {
                !self.without_frame
                    && !self.is_off_the_record
                    && matches!(
                        self.page,
                        Some(
                            RestrictedPage::Conversation
                                | RestrictedPage::SidePanel
                                | RestrictedPage::MiniChat
                        )
                    )
                    && self.browser_id.is_some()
            }
            VAULT_PATH | PAYMENT_POLICY_PATH => {
                self.page == Some(RestrictedPage::Vault) && self.browser_id.is_some()
            }
            PAGE_TRANSLATE_PATH => {
                self.page == Some(RestrictedPage::SidePanel) && self.browser_id.is_some()
            }
            SESSION_ARTIFACT_PATH => self.page == Some(RestrictedPage::Conversation) && self.browser_id.is_some(),
            DEVICE_PATH if self.page == Some(RestrictedPage::ConversationShare) => self.browser_id.is_some(),
            DEVICE_PATH => matches!(self.page, Some(RestrictedPage::CloudSync | RestrictedPage::RemoteTasks | RestrictedPage::DeviceManagement)),
            REMOTE_EXECUTOR_PATH => self.page == Some(RestrictedPage::RemoteTasks) && self.browser_id.is_some(),
            TERMINAL_PATH => self.page == Some(RestrictedPage::Terminal),
            BOOKMARK_SOURCES_PATH => self.page == Some(RestrictedPage::BookmarkSources) && self.browser_id.is_some(),
            HISTORY_SOURCES_PATH => self.page == Some(RestrictedPage::HistorySources) && self.browser_id.is_some(),
            BROWSER_IMPORT_PATH => self.page == Some(RestrictedPage::BrowserImport) && self.browser_id.is_some(),
            USAGE_REPORT_PATH => self.page == Some(RestrictedPage::UsageReport) && self.browser_id.is_some(),
            AUTO_SYNC_PATH | ACTIVITY_WORKER | AUDIBLE_SYNC_PATH => {
                self.without_frame && self.browser_id.is_none()
            }
            SELECTION_PROMPT_PATH => {
                !self.without_frame
                    && !self.is_off_the_record
                    && matches!(
                        self.page,
                        Some(
                            RestrictedPage::Conversation
                                | RestrictedPage::SidePanel
                                | RestrictedPage::MiniChat
                        )
                    )
                    && self.browser_id.is_some()
            }
            ACTIVITY_SETTINGS | ACTIVITY_DIGEST_PATH => self.page == Some(RestrictedPage::Activity) && self.browser_id.is_some(),
            BOOKMARK_OUTBOX_PATH | SAVED_SYNC_PATH => self.page == Some(RestrictedPage::CloudSync) && self.browser_id.is_some(),
            DURABLE_DOWNLOADS_PATH => self.page == Some(RestrictedPage::DurableDownloads) && self.browser_id.is_some(),
            PROFILES_PATH => self.page == Some(RestrictedPage::Profiles) && self.browser_id.is_some(),
            STARTUP_PAGES_PATH => self.page == Some(RestrictedPage::Startup) && self.browser_id.is_some(),
            STARTUP_SETTINGS_PATH => !self.without_frame
                && self.page == Some(RestrictedPage::StartupSettings)
                && self.browser_id.is_some()
                && self.document_frame_id.is_some_and(|id| !id.is_empty()),
            DEFAULT_APPS_PATH
            | PROJECT_DOCUMENT_PREVIEW_PATH
            | UPDATE_CHECK_PATH
            | DIAGNOSTICS_PATH
            | CHANNELS_PATH
            | EXTENSIONS_PATH
            | MEDIA_PREFS_PATH
            | TAB_SLEEP_PATH
            | ADBLOCK_PATH
            | BROWSER_SETTINGS_PATH
            | SHORTCUTS_PATH => {
                self.page == Some(RestrictedPage::Settings) && self.browser_id.is_some()
            }
            WORKSPACE_SESSIONS_PATH => {
                !self.without_frame
                    && !self.is_off_the_record
                    && self.page == Some(RestrictedPage::FrameChrome)
                    && self.browser_id.is_some()
            }
            READER_MODE_PATH => {
                !self.without_frame
                    && matches!(
                        self.page,
                        Some(RestrictedPage::FrameChrome | RestrictedPage::Reader)
                    )
                    && self.browser_id.is_some()
            }
            MEMORY_STATS_PATH => {
                !self.without_frame
                    && !self.is_off_the_record
                    && matches!(
                        self.page,
                        Some(RestrictedPage::FrameChrome | RestrictedPage::Settings)
                    )
                    && self.browser_id.is_some()
            }
            RESEARCH_COMPARE_PATH => {
                !self.without_frame
                    && !self.is_off_the_record
                    && matches!(
                        self.page,
                        Some(
                            RestrictedPage::Conversation
                                | RestrictedPage::SidePanel
                                | RestrictedPage::MiniChat
                        )
                    )
                    && self.browser_id.is_some()
            }
            _ => true,
        }
    }
}

fn restricted_route(path: &str) -> bool {
    if matches!(path, SETTINGS_CONTROLS_PATH | NEWTAB_SEARCH_PATH | NEWTAB_NAVIGATE_PATH | MINI_POPUP_OPEN_PATH) { return true; }
    matches!(path, ATTACH_FILE_PATH | VAULT_PATH | PAYMENT_POLICY_PATH | PAGE_TRANSLATE_PATH | CHANNELS_PATH | EXTENSIONS_PATH | MEDIA_PREFS_PATH | TAB_SLEEP_PATH | MEMORY_STATS_PATH | ADBLOCK_PATH | BROWSER_SETTINGS_PATH | WORKSPACE_SESSIONS_PATH | READER_MODE_PATH | RESEARCH_COMPARE_PATH | AUDIBLE_SYNC_PATH | SELECTION_PROMPT_PATH | SHORTCUTS_PATH | DEVICE_PATH | REMOTE_EXECUTOR_PATH | TERMINAL_PATH | PROFILES_PATH | DEFAULT_APPS_PATH | UPDATE_CHECK_PATH | DIAGNOSTICS_PATH | PROJECT_DOCUMENT_PREVIEW_PATH | STARTUP_PAGES_PATH | STARTUP_SETTINGS_PATH | DURABLE_DOWNLOADS_PATH | BOOKMARK_OUTBOX_PATH | SAVED_SYNC_PATH | AUTO_SYNC_PATH | ACTIVITY_SETTINGS | ACTIVITY_WORKER | ACTIVITY_DIGEST_PATH | USAGE_REPORT_PATH | BOOKMARK_SOURCES_PATH | HISTORY_SOURCES_PATH | BROWSER_IMPORT_PATH | SESSION_ARTIFACT_PATH)
}

use std::sync::atomic::AtomicU8;

fn vault_summary_atomic_bits() -> &'static (AtomicU8, AtomicU64, AtomicBool) {
    // state bits: 0 = uninitialized, 1 = (false,false), 2 = (true,false), 3 = (true,true)
    static STATE: OnceLock<(AtomicU8, AtomicU64, AtomicBool)> = OnceLock::new();
    STATE.get_or_init(|| (AtomicU8::new(0), AtomicU64::new(0), AtomicBool::new(false)))
}

fn decode_vault_summary_bits(bits: u8) -> (bool, bool) {
    match bits {
        2 => (true, false),
        3 => (true, true),
        _ => (false, false),
    }
}

fn encode_vault_summary_bits(has_vault: bool, locked: bool) -> u8 {
    match (has_vault, locked) {
        (true, true) => 3,
        (true, false) => 2,
        (false, _) => 1,
    }
}

fn refresh_vault_summary_from_profile() {
    let Some(cfg) = config::try_get() else {
        return;
    };
    let summary = match naru_browser::shell_core::vault::handle_request(
        &cfg.profile_dir,
        0,
        br#"{"action":"lock_status"}"#,
    ) {
        Ok(reply) => {
            let state = reply
                .get("lock")
                .and_then(|lock| lock.get("state"))
                .and_then(serde_json::Value::as_str);
            match state {
                Some("locked") => (true, true),
                Some("unlocked") => (true, false),
                _ => (false, false),
            }
        }
        Err(_) => (false, false),
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let (state_atom, last_ms, _) = vault_summary_atomic_bits();
    state_atom.store(
        encode_vault_summary_bits(summary.0, summary.1),
        Ordering::Release,
    );
    last_ms.store(now_ms, Ordering::Release);
}

fn invalidate_vault_summary_cache() {
    let (state_atom, last_ms, refresh_pending) = vault_summary_atomic_bits();
    last_ms.store(0, Ordering::Release);
    state_atom.store(0, Ordering::Release);
    refresh_vault_summary_from_profile();
    refresh_pending.store(false, Ordering::Release);
}

/// Read-only Vault lock state summary for the custom frame topbar badge.
/// Zero synchronous disk I/O on the CEF I/O thread; background-refreshed every 1500ms or on Vault mutation.
fn vault_lock_summary() -> (bool, bool) {
    const TTL_MS: u64 = 1500;
    let (state_atom, last_ms, refresh_pending) = vault_summary_atomic_bits();
    let cur = state_atom.load(Ordering::Acquire);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let age = now_ms.saturating_sub(last_ms.load(Ordering::Acquire));
    if (cur == 0 || age >= TTL_MS)
        && config::try_get().is_some()
        && !refresh_pending.swap(true, Ordering::AcqRel)
        && std::thread::Builder::new()
            .name("naru-vault-summary".into())
            .spawn(|| {
                refresh_vault_summary_from_profile();
                vault_summary_atomic_bits().2.store(false, Ordering::Release);
            })
            .is_err()
    {
        refresh_pending.store(false, Ordering::Release);
    }
    decode_vault_summary_bits(cur)
}

fn command_plan(body: Result<Vec<u8>, BodyFault>, terminal: bool, context: RequestContext<'_>) -> Plan {
    let Ok(body) = body else {
        return Plan::Ready(Reply::command(Err(CommandError::BadCommand)));
    };
    let Ok(command) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return Plan::Ready(Reply::command(Err(CommandError::BadCommand)));
    };
    let Some(kind) = command.get("type").and_then(serde_json::Value::as_str) else {
        return Plan::Ready(Reply::command(Err(CommandError::BadCommand)));
    };
    if matches!(kind, "ai_context_region" | "ai_send")
        && (context.is_off_the_record || context.page == Some(RestrictedPage::Vault))
    {
        return Plan::Ready(Reply::refused(403, "Forbidden", SENSITIVE_IMAGE_BLOCKED));
    }
    let allowed = if terminal {
        kind == "terminal_open"
    } else {
        !matches!(kind, "terminal_open" | "naru_device_request" | "naru_remote_executor" | "naru_bookmark_outbox" | "naru_sync_credential" | "naru_auto_sync" | "ai_session_send_message")
    };
    if !allowed {
        return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_command"));
    }
    // Dispatch the same parsed object used to check its type. A duplicate
    // tag cannot give the shell a different command from the one checked here.
    let target_id = command
        .get("target_id")
        .or_else(|| command.get("tab"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let serialized = command.to_string().into_bytes();
    if kind == "ai_context_region" {
        return Plan::CheckedRegionCommand {
            browser_id: context.browser_id,
            target_id,
            body: serialized,
        };
    }
    Plan::Command(serialized)
}

enum UploadHeaders {
    Attachment {
        name: String,
        content_type: String,
        pasted: bool,
        browser_id: Option<i32>,
        provenance: AttachmentProvenance,
    },
    ProjectDocument { name: String },
    Artifact { conversation: String, path: String, name: String },
}

fn artifact_headers(conversation: String, path: &str, name: &str) -> Option<UploadHeaders> {
    // The core validates the active conversation and canonical artifact path before writing.
    if conversation.len() != 36 || path.is_empty() || name.is_empty() {
        return None;
    }
    Some(UploadHeaders::Artifact {
        conversation,
        path: percent_decode(path)?,
        name: percent_decode(name)?,
    })
}

/// Allows only safe `http://` or `https://` URLs (without credentials or internal `.naru.invalid` API hosts)
/// when `sidepanel.html?framed=1` asks the frame host to open a citation tab.
fn is_allowed_sidepanel_create_tab_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    let scheme = parsed.scheme();
    if (scheme != "http" && scheme != "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower_host = host.trim_end_matches('.').to_ascii_lowercase();
    !lower_host.is_empty() && lower_host != "naru.invalid" && !lower_host.ends_with(".naru.invalid")
}

fn route(
    method: &str,
    path: &str,
    query: &str,
    context: RequestContext<'_>,
    body: Result<Vec<u8>, BodyFault>,
    upload: Option<UploadHeaders>,
) -> Plan {
    if context.is_off_the_record && method != "OPTIONS" && !is_off_the_record_allowed_route(path) {
        return Plan::Ready(Reply::refused(403, "Forbidden", "OffTheRecordRestricted"));
    }
    if context.initiator != config::shell_origin() {
        let reply = if path == STARTUP_SETTINGS_PATH {
            Reply::refused(403, "Forbidden", STARTUP_SETTINGS_REFUSED)
        } else {
            Reply::error(403, "Forbidden", "forbidden_origin")
        };
        return Plan::Ready(Reply {
            allow_origin: false,
            ..reply
        });
    }
    if method != "OPTIONS" && restricted_route(path) && (!context.allows(path) || !query.is_empty()) {
        if path == STARTUP_SETTINGS_PATH {
            return Plan::Ready(Reply::refused(403, "Forbidden", STARTUP_SETTINGS_REFUSED));
        }
        return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
    }
    if matches!(path, SETTINGS_CONTROLS_PATH | NEWTAB_SEARCH_PATH | NEWTAB_NAVIGATE_PATH) {
        return settings_routes::plan(method, path, query, context, body);
    }
    match (method, path) {
        ("OPTIONS", _) => Plan::Ready(Reply::new(204, "No Content", "")),
        ("POST", MINI_POPUP_OPEN_PATH) => match body {
            Ok(bytes) if bytes == b"{}" => Plan::OpenMiniPopup,
            Err(BodyFault::TooLarge) => Plan::Ready(Reply::error(413, "Payload Too Large", "body_too_large")),
            _ => Plan::Ready(Reply::error(400, "Bad Request", "invalid_request")),
        },
        (_, MINI_POPUP_OPEN_PATH) => Plan::Ready(Reply::error(405, "Method Not Allowed", "method_not_allowed")),
        ("GET", "/v1/ping") => {
            let config = config::get();
            Plan::Ready(Reply::new(
                200,
                "OK",
                format!(
                    r#"{{"ok":true,"name":"naru-cef","version":{},"profile":{},"fresh_profile":{},"time_ms":{}}}"#,
                    json_string(env!("CARGO_PKG_VERSION")),
                    json_string(&config.profile_dir.to_string_lossy()),
                    config.fresh_profile,
                    unix_ms()
                ),
            ))
        }
        // Sent by the service worker each time it starts (background.js).
        ("POST", "/v1/ready") => Plan::Ready(Reply::new(200, "OK", r#"{"ok":true}"#)),
        ("POST", "/v1/command") => command_plan(body, false, context),
        ("POST", TERMINAL_PATH) => command_plan(body, true, context),
        ("POST", VAULT_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Vault { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", PROFILES_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Profiles { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", STARTUP_PAGES_PATH) => {
            let urls = crate::startup::take_pages(context.browser_id);
            Plan::Ready(Reply::new(200, "OK", serde_json::json!({ "pages": urls }).to_string()))
        }
        ("POST", STARTUP_SETTINGS_PATH) => {
            let request = body.ok().and_then(|body| crate::startup::SettingsRequest::parse(&body));
            match (context.browser_id, context.document_frame_id, request) {
                (Some(browser_id), Some(frame_id), Some(request)) => {
                    Plan::StartupSettings { browser_id, frame_id: frame_id.to_owned(), request }
                }
                _ => Plan::Ready(Reply::refused(400, "Bad Request", "시작 설정 요청을 읽을 수 없습니다.")),
            }
        }
        (_, STARTUP_SETTINGS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "시작 설정 요청 방식을 확인해 주세요.",
        )),
        ("POST", HISTORY_SOURCES_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 2048 => Plan::HistorySources { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", BOOKMARK_SOURCES_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 2048 => Plan::BookmarkSources { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", BROWSER_IMPORT_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= naru_browser::browser_import::MAX_REQUEST_BYTES => {
                Plan::BrowserImport { browser_id, body }
            }
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, BROWSER_IMPORT_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "브라우저 가져오기 요청 방식을 확인해 주세요.",
        )),
        ("POST", USAGE_REPORT_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 256 => Plan::UsageReport { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", ACTIVITY_SETTINGS) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 16 * 1024 => Plan::ActivitySettings { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", ACTIVITY_WORKER) => match body {
            Ok(body) if body.len() <= 1024 => Plan::ActivityWorker(body),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", ACTIVITY_DIGEST_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= MAX_ACTIVITY_DIGEST_BODY_BYTES => {
                Plan::ActivityDigest { browser_id, body }
            }
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, ACTIVITY_DIGEST_PATH) => Plan::Ready(Reply::refused(
            405,
            "Method Not Allowed",
            "활동 요약 요청 방식을 확인해 주세요.",
        )),
        ("POST", AUTO_SYNC_PATH) => match body {
            Ok(body) if body.len() <= 2048 => Plan::AutoSync(body),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", AUDIBLE_SYNC_PATH) => match body {
            Ok(body) if body.len() <= 16 * 1024 => Plan::AudibleSync(body),
            Err(BodyFault::TooLarge) => Plan::Ready(Reply::refused(
                413,
                "Payload Too Large",
                "오디오 상태 동기화 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, AUDIBLE_SYNC_PATH) => Plan::Ready(Reply::refused(
            405,
            "Method Not Allowed",
            "오디오 상태 동기화 요청 방식을 확인해 주세요.",
        )),
        ("GET", SELECTION_PROMPT_PATH) => match context.browser_id {
            Some(browser_id) => Plan::SelectionPrompt {
                browser_id,
                method_get: true,
                body: Vec::new(),
            },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", SELECTION_PROMPT_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 4096 => Plan::SelectionPrompt {
                browser_id,
                method_get: false,
                body,
            },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, SELECTION_PROMPT_PATH) => Plan::Ready(Reply::refused(
            405,
            "Method Not Allowed",
            "선택 텍스트 프롬프트 요청 방식을 확인해 주세요.",
        )),
        ("POST", SAVED_SYNC_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 72 * 1024 => Plan::SavedSync { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", BOOKMARK_OUTBOX_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 64 * 1024 => Plan::BookmarkOutbox { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", DURABLE_DOWNLOADS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) if body.len() <= 8192 => Plan::DurableDownloads { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", DEFAULT_APPS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::DefaultApps { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", UPDATE_CHECK_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::UpdateCheck { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, UPDATE_CHECK_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "업데이트 확인 요청 방식을 확인해 주세요.",
        )),
        ("POST", DIAGNOSTICS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Diagnostics { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, DIAGNOSTICS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "진단 요청 방식을 확인해 주세요.",
        )),
        ("POST", CHANNELS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Channels { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, CHANNELS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "채널 설정 요청 방식을 확인해 주세요.",
        )),
        ("POST", EXTENSIONS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Extensions { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "확장 프로그램 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, EXTENSIONS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "확장 프로그램 요청 방식을 확인해 주세요.",
        )),
        ("POST", MEDIA_PREFS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::MediaPrefs { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "미디어 설정 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, MEDIA_PREFS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "미디어 설정 요청 방식을 확인해 주세요.",
        )),
        ("POST", TAB_SLEEP_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::TabSleep { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "탭 절전 설정 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, TAB_SLEEP_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "탭 절전 요청 방식을 확인해 주세요.",
        )),
        ("GET", MEMORY_STATS_PATH) => match context.browser_id {
            Some(browser_id) => Plan::MemoryStats {
                browser_id,
                method_get: true,
                body: Vec::new(),
            },
            None => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", MEMORY_STATS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::MemoryStats {
                browser_id,
                method_get: false,
                body,
            },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "메모리 절전 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, MEMORY_STATS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "메모리 상태 요청 방식을 확인해 주세요.",
        )),
        ("POST", ADBLOCK_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Adblock { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "광고 차단 설정 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, ADBLOCK_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "광고 차단 요청 방식을 확인해 주세요.",
        )),
        ("GET", BROWSER_SETTINGS_PATH) => match context.browser_id {
            Some(browser_id) => Plan::BrowserSettings { browser_id, method_get: true, body: Vec::new() },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", BROWSER_SETTINGS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::BrowserSettings { browser_id, method_get: false, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "검색 엔진 설정 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, BROWSER_SETTINGS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "검색 엔진 설정 요청 방식을 확인해 주세요.",
        )),
        ("GET", SHORTCUTS_PATH) => match context.browser_id {
            Some(browser_id) => Plan::Shortcuts { browser_id, method_get: true, body: Vec::new() },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", SHORTCUTS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::Shortcuts { browser_id, method_get: false, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "단축키 설정 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, SHORTCUTS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "단축키 요청 방식을 확인해 주세요.",
        )),
        ("POST", PAYMENT_POLICY_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::PaymentPolicy { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, PAYMENT_POLICY_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "결제 정책 요청 방식을 확인해 주세요.",
        )),
        ("POST", PAGE_TRANSLATE_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::PageTranslate { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, PAGE_TRANSLATE_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "페이지 번역 요청 방식을 확인해 주세요.",
        )),
        ("GET", FRAME_PATH) => {
            let Some(browser_id) = context.browser_id else {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            };
            if context.without_frame || context.is_off_the_record {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            }
            let is_chrome = context.page == Some(RestrictedPage::FrameChrome);
            let skip_vault = query.split('&').any(|kv| kv == "pane=sidebar");
            let since = since_of(query);
            let wait_ms = query_value(query, "wait_ms")
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(DEFAULT_FRAME_WAIT_MS, |v| v.clamp(100, MAX_FRAME_WAIT_MS));
            if since > 0
                && crate::frame::current_revision() == since
                && FRAME_WAITERS.load(Ordering::Acquire) < MAX_FRAME_WAITERS
            {
                return Plan::FrameWait {
                    browser_id,
                    is_chrome,
                    skip_vault,
                    since,
                    wait_ms,
                };
            }
            let body = crate::frame::snapshot_for_caller(browser_id, is_chrome, || {
                if skip_vault {
                    (false, true)
                } else {
                    vault_lock_summary()
                }
            })
            .to_string();
            Plan::Ready(Reply::new(200, "OK", body))
        }
        ("POST", FRAME_PATH) => {
            let Some(caller_id) = context.browser_id else {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            };
            if context.without_frame || context.is_off_the_record || !query.is_empty() {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            }
            match body {
                Ok(body) if body.len() <= 64 * 1024 => {
                    match crate::frame::parse_frame_action(&body) {
                        Ok((explicit_wid, action)) => {
                            let is_chrome = context.page == Some(RestrictedPage::FrameChrome);
                            let allowed_from_any_extension_page = matches!(
                                action,
                                crate::frame::FrameAction::OpenNaruPage { .. }
                                    | crate::frame::FrameAction::SetSidePanelOpen(_)
                                    | crate::frame::FrameAction::NewPrivateWindow
                            );
                            let allowed_from_sidepanel_web_tab =
                                context.page == Some(RestrictedPage::SidePanel)
                                    && matches!(
                                        &action,
                                        crate::frame::FrameAction::CreateTab { url, .. }
                                            if is_allowed_sidepanel_create_tab_url(url)
                                    );
                            if (!(allowed_from_any_extension_page || allowed_from_sidepanel_web_tab)
                                || explicit_wid.is_some())
                                && !is_chrome
                            {
                                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
                            }
                            let scheduled = crate::frame::dispatch_action(
                                caller_id,
                                is_chrome,
                                explicit_wid,
                                action,
                            );
                            if scheduled {
                                Plan::Ready(Reply::new(200, "OK", r#"{"ok":true}"#))
                            } else {
                                Plan::Ready(Reply::unavailable())
                            }
                        }
                        Err((status, msg)) => Plan::Ready(Reply::refused(i32::from(status), "Bad Request", msg)),
                    }
                }
                Err(BodyFault::TooLarge) => {
                    Plan::Ready(Reply::refused(413, "Payload Too Large", "프레임 요청이 너무 큽니다."))
                }
                _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
            }
        }
        (_, FRAME_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "프레임 요청 방식을 확인해 주세요.",
        )),
        ("GET", FRAME_SUGGEST_PATH) => {
            let Some(browser_id) = context.browser_id else {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            };
            if context.without_frame
                || context.is_off_the_record
                || context.page != Some(RestrictedPage::FrameChrome)
            {
                return Plan::Ready(Reply::error(403, "Forbidden", "forbidden_surface"));
            }
            let q = url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let body = crate::frame::suggest_for_caller(browser_id, &q).to_string();
            Plan::Ready(Reply::new(200, "OK", body))
        }
        (_, FRAME_SUGGEST_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "프레임 추천 요청 방식을 확인해 주세요.",
        )),
        ("GET", WORKSPACE_SESSIONS_PATH) => match context.browser_id {
            Some(browser_id) => Plan::WorkspaceSessions { browser_id, method_get: true, body: Vec::new() },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", WORKSPACE_SESSIONS_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::WorkspaceSessions { browser_id, method_get: false, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "워크스페이스 세션 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, WORKSPACE_SESSIONS_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "워크스페이스 세션 요청 방식을 확인해 주세요.",
        )),
        ("POST", READER_MODE_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::ReaderMode { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "리더 모드 요청이 너무 큽니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, READER_MODE_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "리더 모드 요청 방식을 확인해 주세요.",
        )),
        ("POST", RESEARCH_COMPARE_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::ResearchCompare { browser_id, body },
            (_, Err(BodyFault::TooLarge)) => Plan::Ready(Reply::refused(
                413, "Payload Too Large", "리서치 비교 요청이 허용 크기(1 MiB)를 초과했습니다.",
            )),
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        (_, RESEARCH_COMPARE_PATH) => Plan::Ready(Reply::refused(
            405, "Method Not Allowed", "리서치 비교 요청 방식을 확인해 주세요.",
        )),
        ("POST", SESSION_ARTIFACT_PATH) => match (context.browser_id, body, upload) {
            (Some(browser_id), Ok(body), Some(UploadHeaders::Artifact { conversation, path, name })) => {
                Plan::AddArtifact { browser_id, conversation, path, name, body }
            }
            (_, Err(BodyFault::TooLarge), _) => Plan::Ready(Reply::refused(413, "Payload Too Large", "파일당 최대 16 MiB까지 추가할 수 있습니다.")),
            _ => Plan::Ready(Reply::refused(400, "Bad Request", UPLOAD_UNREADABLE)),
        },
        ("POST", PROJECT_DOCUMENT_PREVIEW_PATH) => match (context.browser_id, body, upload) {
            (Some(browser_id), Ok(body), Some(UploadHeaders::ProjectDocument { name })) => {
                Plan::ProjectDocumentPreview { browser_id, name, body }
            }
            (_, Err(BodyFault::TooLarge), _) => {
                Plan::Ready(Reply::refused(413, "Payload Too Large", STAGED_TOO_LARGE))
            }
            _ => Plan::Ready(Reply::refused(400, "Bad Request", UPLOAD_UNREADABLE)),
        },
        ("POST", DEVICE_PATH) => match (context.page, body) {
            (Some(RestrictedPage::ConversationShare), Ok(body)) => match context.browser_id {
                Some(browser_id) => Plan::ConversationShare { browser_id, body },
                None => Plan::Ready(Reply::unavailable()),
            },
            (Some(RestrictedPage::CloudSync), Ok(body)) => Plan::Device { surface: "cloud-sync", body },
            (Some(RestrictedPage::RemoteTasks), Ok(body)) => Plan::Device { surface: "remote-tasks", body },
            (Some(RestrictedPage::DeviceManagement), Ok(body)) => Plan::Device { surface: "device-management", body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        ("POST", REMOTE_EXECUTOR_PATH) => match (context.browser_id, body) {
            (Some(browser_id), Ok(body)) => Plan::RemoteExecutor { browser_id, body },
            _ => Plan::Ready(Reply::command(Err(CommandError::BadCommand))),
        },
        // What the file is, and whether it may be attached, is decided by the
        // shell core; here we bound body size and block sensitive image sources.
        ("POST", ATTACH_FILE_PATH) => match (body, upload) {
            (
                Ok(mut body),
                Some(UploadHeaders::Attachment {
                    name,
                    content_type,
                    pasted,
                    browser_id,
                    provenance,
                }),
            ) => {
                let unsafe_source_url = provenance.source_url.as_deref().is_some_and(|u| {
                    !naru_browser::ai::claude_image::is_allowed_external_image_source_url(u)
                });
                if provenance.source_vault || unsafe_source_url {
                    naru_browser::ai::claude_image::scrub_vec(&mut body);
                    Plan::Ready(Reply::refused(403, "Forbidden", SENSITIVE_IMAGE_BLOCKED))
                } else {
                    Plan::AttachFile {
                        name,
                        content_type,
                        pasted,
                        browser_id,
                        provenance,
                        body,
                    }
                }
            }
            (Err(BodyFault::TooLarge), _) => {
                Plan::Ready(Reply::refused(413, "Payload Too Large", STAGED_TOO_LARGE))
            }
            _ => Plan::Ready(Reply::refused(400, "Bad Request", UPLOAD_UNREADABLE)),
        },
        ("GET", "/v1/state") => Plan::State(since_of(query)),
        // Which file it is, and whether it may be handed out, is decided by
        // the library; a request without both values names none.
        // Unknown representations are rejected.
        ("GET", SESSION_FILE_PATH) => {
            let format_given =
                query.split('&').any(|pair| pair == "format" || pair.starts_with("format="));
            let format = match (format_given, query_value(query, "format").as_deref()) {
                (false, _) => Some(SessionFormat::Original),
                (true, Some("pdf-text")) => Some(SessionFormat::PdfText),
                (true, Some("text-preview")) => Some(SessionFormat::TextPreview),
                (true, Some("document-text")) => Some(SessionFormat::DocumentText),
                (true, _) => None,
            };
            match (query_value(query, "conversation"), query_value(query, "path"), format) {
                (Some(conversation), Some(path), Some(format)) => {
                    Plan::SessionFile { conversation, path, format }
                }
                _ => Plan::Ready(Reply::error(400, "Bad Request", "bad_session_file")),
            }
        }
        ("GET", "/v1/import") => Plan::Import(peek_of(query)),
        // The URL travels in the body so that it never reaches the request log.
        ("POST", "/v1/popup-intent") => match body.as_deref().ok().and_then(crate::popups::reply) {
            Some(reply) => Plan::Ready(Reply::new(200, "OK", reply)),
            None => Plan::Ready(Reply::error(400, "Bad Request", "bad_popup_intent")),
        },
        // What the built-in extension did with a tab of the agent.
        ("POST", "/v1/agent-tab-group") => {
            match body.as_deref().ok().and_then(crate::rt_engine::group_report) {
                Some(reply) => Plan::Ready(Reply::new(200, "OK", reply)),
                None => Plan::Ready(Reply::error(400, "Bad Request", "bad_agent_tab_group")),
            }
        }
        ("POST", "/v1/import/result") => match body {
            Ok(body) => Plan::ImportResult(body),
            Err(_) => Plan::Ready(Reply::error(400, "Bad Request", "bad_result")),
        },
        _ => Plan::Ready(Reply::error(404, "Not Found", "not_found")),
    }
}

fn is_api_url(url: &str) -> bool {
    url.strip_prefix("https://")
        .map(|rest| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .is_some_and(|host| host.eq_ignore_ascii_case(config::API_HOST))
}

/// Builds the response for one API request. `initiator` is the origin Chromium
/// recorded for the request (`request_initiator`), not a header a page can set.
fn respond(
    via: &str,
    initiator: &str,
    browser: Option<&mut Browser>,
    frame: Option<&mut Frame>,
    request: &Request,
) -> ResourceHandler {
    let url = CefString::from(&request.url()).to_string();
    let method = CefString::from(&request.method()).to_string();
    let origin_header =
        CefString::from(&request.header_by_name(Some(&CefString::from("Origin")))).to_string();
    let frame_url = frame
        .as_ref()
        .map(|frame| CefString::from(&frame.url()).to_string())
        .unwrap_or_else(|| String::from("<no frame>"));
    let (path, query) = path_and_query(&url);
    let page = restricted_page(&frame_url, frame.as_ref().is_some_and(|frame| frame.is_main() != 0));
    let document_frame_id = frame.as_ref()
        .filter(|frame| frame.is_valid() != 0 && (path == STARTUP_SETTINGS_PATH
            && page == Some(RestrictedPage::StartupSettings)
            || matches!(path, SETTINGS_CONTROLS_PATH | NEWTAB_SEARCH_PATH | NEWTAB_NAVIGATE_PATH)
                && !url.contains('?') && !frame_url.split('#').next().unwrap_or("").contains('?')))
        .map(|frame| CefString::from(&frame.identifier()).to_string());
    let is_off_the_record = browser.as_ref().is_some_and(|b| crate::tabs::is_off_the_record(b));
    let context = RequestContext {
        initiator,
        without_frame: frame.is_none(),
        page,
        browser_id: browser.map(|browser| browser.identifier()),
        document_frame_id: document_frame_id.as_deref(),
        is_off_the_record,
    };
    // Inspect the origin and frame before copying the bodies of restricted requests.
    let upload = method == "POST" && matches!(path, ATTACH_FILE_PATH | PROJECT_DOCUMENT_PREVIEW_PATH | SESSION_ARTIFACT_PATH);
    let restricted = restricted_route(path);
    let limit = match path {
        ATTACH_FILE_PATH | PROJECT_DOCUMENT_PREVIEW_PATH if upload => MAX_STAGED_BYTES,
        SESSION_ARTIFACT_PATH if upload => MAX_SESSION_FILE_BYTES as usize,
        VAULT_PATH => naru_browser::shell_core::vault::sync_crypto::MAX_SYNC_ENVELOPE_BYTES + 8 * 1024,
        CHANNELS_PATH => 64 * 1024,
        EXTENSIONS_PATH => naru_browser::browser_extensions::MAX_REQUEST_BYTES,
        MEDIA_PREFS_PATH | TAB_SLEEP_PATH | MEMORY_STATS_PATH => 32 * 1024,
        ADBLOCK_PATH => 256 * 1024,
        SETTINGS_CONTROLS_PATH | NEWTAB_SEARCH_PATH | NEWTAB_NAVIGATE_PATH => naru_browser::settings_controls::BODY_LIMIT,
        MINI_POPUP_OPEN_PATH => 2,
        SHORTCUTS_PATH | BROWSER_SETTINGS_PATH => 16 * 1024,
        WORKSPACE_SESSIONS_PATH => 64 * 1024,
        READER_MODE_PATH => 4 * 1024,
        RESEARCH_COMPARE_PATH => MAX_RESEARCH_COMPARE_BODY_BYTES,
        AUDIBLE_SYNC_PATH => 16 * 1024,
        SELECTION_PROMPT_PATH => 4096,
        PAYMENT_POLICY_PATH => naru_browser::shell_core::vault::payment_policy::MAX_REQUEST_BYTES,
        PAGE_TRANSLATE_PATH => crate::page_translate_cdp::MAX_PAGE_TRANSLATE_BODY_BYTES,
        FRAME_PATH => 64 * 1024,
        REMOTE_EXECUTOR_PATH => naru_browser::device_service::remote_host::MAX_EXECUTOR_REQUEST_BYTES,
        ACTIVITY_SETTINGS => 16 * 1024,
        ACTIVITY_WORKER => 1024,
        ACTIVITY_DIGEST_PATH => MAX_ACTIVITY_DIGEST_BODY_BYTES,
        TERMINAL_PATH => 4_096,
        PROFILES_PATH => naru_browser::profile_family::MAX_REQUEST_BYTES,
        DEFAULT_APPS_PATH => crate::default_apps::MAX_REQUEST_BYTES,
        UPDATE_CHECK_PATH => naru_browser::update_check::MAX_REQUEST_BYTES,
        DIAGNOSTICS_PATH => naru_browser::diagnostics::MAX_REQUEST_BYTES,
        BROWSER_IMPORT_PATH => naru_browser::browser_import::MAX_REQUEST_BYTES,
        _ => MAX_COMMAND_BYTES,
    };
    let wrong_origin = (upload || restricted) && initiator != config::shell_origin();
    let method_ok = method == "POST"
        || (matches!(path, SHORTCUTS_PATH | BROWSER_SETTINGS_PATH | WORKSPACE_SESSIONS_PATH) && method == "GET");
    let wrong_surface = restricted && (!context.allows(path) || !query.is_empty() || !method_ok);
    let headers = if upload && !wrong_origin && !wrong_surface {
        let name = header(request, "X-Naru-File-Name");
        match path {
            SESSION_ARTIFACT_PATH => artifact_headers(
                header(request, "X-Naru-Conversation-Id"), &header(request, "X-Naru-Artifact-Path"), &name,
            ),
            PROJECT_DOCUMENT_PREVIEW_PATH => Some(UploadHeaders::ProjectDocument { name }),
            _ => {
                let raw_src_url = header(request, "X-Naru-Source-Url");
                let trimmed_src_url = raw_src_url.trim();
                let source_url = if trimmed_src_url.is_empty() {
                    None
                } else if trimmed_src_url.len() <= 2048 {
                    Some(trimmed_src_url.to_owned())
                } else {
                    Some(String::new())
                };
                let source_vault = header(request, "X-Naru-Source-Vault").trim() == "1";
                let source_tab_id = {
                    let raw_tid = header(request, "X-Naru-Source-Tab-Id");
                    let tid_s = raw_tid.trim();
                    if tid_s.is_empty() {
                        None
                    } else {
                        Some(tid_s.parse::<i32>().unwrap_or(-1))
                    }
                };
                let raw_origin = header(request, "X-Naru-Upload-Origin");
                let origin_trim = raw_origin.trim().to_ascii_lowercase();
                let upload_origin = (!origin_trim.is_empty() && origin_trim.len() <= 32)
                    .then_some(origin_trim);
                Some(UploadHeaders::Attachment {
                    name,
                    content_type: header(request, "Content-Type"),
                    pasted: header(request, "X-Naru-Pasted-Text").trim() == "1",
                    browser_id: context.browser_id,
                    provenance: AttachmentProvenance {
                        source_url,
                        source_vault,
                        source_tab_id,
                        upload_origin,
                    },
                })
            }
        }
    } else {
        None
    };
    let body = if wrong_origin || wrong_surface || (upload && headers.is_none()) {
        Ok(Vec::new())
    } else {
        read_body(request, limit)
    };
    let body_size = match &body {
        Ok(body) => format!("{}B", body.len()),
        Err(BodyFault::TooLarge) => format!(">{limit}B"),
        Err(BodyFault::Unreadable) => String::from("unreadable"),
    };
    let plan = route(&method, path, query, context, body, headers);
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let outcome = match &plan {
        Plan::Ready(reply) => reply.status.to_string(),
        Plan::Command(_) | Plan::CheckedRegionCommand { .. } => String::from("command"),
        Plan::Vault { .. } => String::from("vault"),
        Plan::Profiles { .. } => String::from("profiles"),
        Plan::StartupSettings { .. } => String::from("startup-settings"),
        Plan::DefaultApps { .. } => String::from("default-apps"),
        Plan::UpdateCheck { .. } => String::from("update-check"),
        Plan::Diagnostics { .. } => String::from("diagnostics"),
        Plan::Channels { .. } => String::from("channels"),
        Plan::Extensions { .. } => String::from("extensions"),
        Plan::MediaPrefs { .. } => String::from("media-prefs"),
        Plan::TabSleep { .. } => String::from("tab-sleep"),
        Plan::MemoryStats { .. } => String::from("memory-stats"),
        Plan::Adblock { .. } => String::from("adblock"),
        Plan::BrowserSettings { .. } => String::from("browser-settings"),
        Plan::SettingsControl { .. } => String::from("settings-control"),
        Plan::OpenMiniPopup => String::from("mini-popup-open"),
        Plan::WorkspaceSessions { .. } => String::from("workspace-sessions"),
        Plan::ReaderMode { .. } => String::from("reader-mode"),
        Plan::ResearchCompare { .. } => String::from("research-compare"),
        Plan::AudibleSync(_) => String::from("audible-sync"),
        Plan::SelectionPrompt { .. } => String::from("selection-prompt"),
        Plan::FrameWait { since, .. } => format!("frame-wait since={since}"),
        Plan::Shortcuts { .. } => String::from("shortcuts"),
        Plan::PaymentPolicy { .. } => String::from("payment-policy"),
        Plan::PageTranslate { .. } => String::from("page-translate"),
        Plan::ProjectDocumentPreview { .. } => String::from("project-document-preview"),
        Plan::AddArtifact { .. } => String::from("session-artifact"),
        Plan::BookmarkSources { .. } => String::from("bookmark-sources"),
        Plan::HistorySources { .. } => String::from("history-sources"),
        Plan::BrowserImport { .. } => String::from("browser-import"),
        Plan::UsageReport { .. } => String::from("usage-report"),
        Plan::DurableDownloads { .. } => String::from("background-download"),
        Plan::BookmarkOutbox { .. } => String::from("bookmark-outbox"),
        Plan::SavedSync { .. } => String::from("saved-sync"),
        Plan::AutoSync(_) => String::from("auto-sync"),
        Plan::ActivitySettings { .. } | Plan::ActivityWorker(_) | Plan::ActivityDigest { .. } => {
            String::from("context-activity")
        }
        Plan::Device { .. } | Plan::ConversationShare { .. } => String::from("device"),
        Plan::RemoteExecutor { .. } => String::from("remote-executor"),
        Plan::AttachFile { .. } => String::from("attach-file"),
        Plan::State(since) => format!("state since={since}"),
        Plan::SessionFile { format: SessionFormat::Original, .. } => String::from("session-file"),
        Plan::SessionFile { format: SessionFormat::PdfText, .. } => String::from("session-file pdf-text"),
        Plan::SessionFile { format: SessionFormat::TextPreview, .. } => String::from("session-file text-preview"),
        Plan::SessionFile { format: SessionFormat::DocumentText, .. } => String::from("session-file document-text"),
        Plan::Import(peek) => format!("import peek={peek}"),
        Plan::ImportResult(_) => String::from("import result"),
    };
    // Keep names, frame state, and omnibox suggest queries (`?q=...`, including Private window topbar)
    // out of persistent request logs (CWE-532 / OTR isolation).
    let omit_request_details = restricted || matches!(path, FRAME_PATH | FRAME_SUGGEST_PATH);
    let logged_url = if matches!(path, SESSION_FILE_PATH | "/v1/command" | FRAME_PATH | FRAME_SUGGEST_PATH) {
        url.split('?').next().unwrap_or_default()
    } else {
        url.as_str()
    };
    let line = if omit_request_details {
        format!("#{id} {via} {method} {path} -> {outcome}")
    } else {
        format!("#{id} {via} {method} {logged_url} initiator={initiator:?} origin_header={origin_header:?} frame={frame_url:?} body={body_size} -> {outcome}")
    };
    // The body is never logged: it carries the user's messages and files.
    // Neither is the name of an uploaded file: it travels in a header, and
    // only the size of the body is in the line.
    if matches!(plan, Plan::State(_) | Plan::FrameWait { .. })
        || matches!(path, FRAME_PATH | FRAME_SUGGEST_PATH)
    {
        log_wait(&line);
    } else {
        log_line(&line);
    }
    ApiResponse::new(
        id,
        Arc::new(Mutex::new(Some(plan))),
        Arc::new(OnceLock::new()),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(Mutex::new(None)),
        Arc::new(AtomicBool::new(false)),
    )
}

fn effective_adblock_initiator(
    browser: Option<&mut Browser>,
    frame: Option<&mut Frame>,
    request: &mut Request,
    request_initiator: Option<&CefString>,
) -> String {
    let raw_init = request_initiator.map(CefString::to_string).unwrap_or_default();
    if !raw_init.is_empty() && !raw_init.eq_ignore_ascii_case("null") {
        return raw_init;
    }
    if let Some(frame) = frame.filter(|f| f.is_valid() != 0) {
        let f_url = CefString::from(&frame.url()).to_string();
        if !f_url.is_empty() {
            return f_url;
        }
    }
    if let Some(mf) = browser
        .and_then(|b| b.main_frame())
        .filter(|mf| mf.is_valid() != 0)
    {
        let mf_url = CefString::from(&mf.url()).to_string();
        if !mf_url.is_empty() {
            return mf_url;
        }
    }
    CefString::from(&request.referrer_url()).to_string()
}

/// Shared by the browser-level handler (CefRequestHandler) and the context-level
/// handler (CefRequestContextHandler; service workers have no browser).
pub fn resource_request_handler(
    via: &'static str,
    browser: Option<&mut Browser>,
    frame: Option<&mut Frame>,
    request: Option<&mut Request>,
    request_initiator: Option<&CefString>,
    disable_default_handling: Option<&mut i32>,
) -> Option<ResourceRequestHandler> {
    let request = request?;
    let url = CefString::from(&request.url()).to_string();
    let initiator = request_initiator.map(CefString::to_string).unwrap_or_default();
    if !is_api_url(&url) {
        let effective_init = effective_adblock_initiator(browser, frame, request, request_initiator);
        let shell_origin = config::shell_origin();
        let is_internal_origin = |orig: &str| {
            orig.starts_with(&shell_origin)
                || orig.starts_with("chrome://")
                || orig.starts_with("devtools://")
                || orig.starts_with("chrome-extension://")
        };
        if !is_internal_origin(&initiator) && !is_internal_origin(&effective_init) {
            let init_opt = (!effective_init.is_empty()).then_some(effective_init.as_str());
            let kind = match request.resource_type() {
                rt if rt == ResourceType::MAIN_FRAME => {
                    if let Some(target) = naru_browser::adblock::global_engine()
                        .youtube_filter_target(
                            &url,
                            init_opt,
                            naru_browser::adblock::ResourceKind::Document,
                        )
                    {
                        return Some(YoutubeFilterRequestHandler::new(target));
                    }
                    return None;
                }
                rt if rt == ResourceType::SUB_FRAME => {
                    naru_browser::adblock::ResourceKind::SubDocument
                }
                rt if rt == ResourceType::SCRIPT
                    || rt == ResourceType::WORKER
                    || rt == ResourceType::SHARED_WORKER
                    || rt == ResourceType::SERVICE_WORKER =>
                {
                    naru_browser::adblock::ResourceKind::Script
                }
                rt if rt == ResourceType::STYLESHEET => {
                    naru_browser::adblock::ResourceKind::Stylesheet
                }
                rt if rt == ResourceType::IMAGE => naru_browser::adblock::ResourceKind::Image,
                rt if rt == ResourceType::FONT_RESOURCE => {
                    naru_browser::adblock::ResourceKind::Font
                }
                rt if rt == ResourceType::MEDIA => naru_browser::adblock::ResourceKind::Media,
                rt if rt == ResourceType::XHR => naru_browser::adblock::ResourceKind::Xhr,
                rt if rt == ResourceType::PING || rt == ResourceType::CSP_REPORT => {
                    naru_browser::adblock::ResourceKind::Ping
                }
                rt if rt == ResourceType::OBJECT => naru_browser::adblock::ResourceKind::Object,
                _ => naru_browser::adblock::ResourceKind::Other,
            };
            naru_browser::adblock::wait_until_initialized(std::time::Duration::from_millis(500));
            match naru_browser::adblock::global_engine().evaluate_request(&url, init_opt, kind) {
                naru_browser::adblock::FilterVerdict::Block {
                    surrogate: Some(surrogate),
                    ..
                } => {
                    return Some(SurrogateResourceRequestHandler::new(surrogate));
                }
                naru_browser::adblock::FilterVerdict::Block {
                    surrogate: None, ..
                } => {
                    return Some(BlockedResourceRequestHandler::new());
                }
                _ => {}
            }
            if let Some(target) = naru_browser::adblock::global_engine()
                .youtube_filter_target(&url, init_opt, kind)
            {
                return Some(YoutubeFilterRequestHandler::new(target));
            }
        }
        return None;
    }
    if std::env::var_os("NARU_CEF_TRACE").is_some() {
        log_line(&format!(
            "trace {via} resource_request_handler initiator={:?}",
            request_initiator.map(CefString::to_string)
        ));
    }
    // Never let an API URL fall through to the network stack.
    if let Some(disable_default_handling) = disable_default_handling {
        *disable_default_handling = 1;
    }
    if initiator == config::shell_origin() {
        // Any call from the built-in extension proves it is loaded and running.
        crate::app::notify_shell_ready();
    }
    Some(ApiResourceRequestHandler::new(via, initiator))
}

wrap_resource_request_handler! {
    struct BlockedResourceRequestHandler;

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CANCEL
        }
    }
}

wrap_resource_request_handler! {
    struct SurrogateResourceRequestHandler {
        surrogate: naru_browser::adblock::SurrogateKind,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn resource_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            Some(SurrogateResourceHandler::new(
                self.surrogate,
                Arc::new(AtomicUsize::new(0)),
            ))
        }
    }
}

wrap_resource_handler! {
    struct SurrogateResourceHandler {
        surrogate: naru_browser::adblock::SurrogateKind,
        offset: Arc<AtomicUsize>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut i32>,
            _callback: Option<&mut Callback>,
        ) -> i32 {
            if let Some(handle_request) = handle_request {
                *handle_request = 1;
            }
            1
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            let Some(response) = response else {
                return;
            };
            let (mime, body) = self.surrogate.payload();
            let mime_only = mime.split(';').next().unwrap_or(mime).trim();
            response.set_status(200);
            response.set_status_text(Some(&CefString::from("OK")));
            response.set_mime_type(Some(&CefString::from(mime_only)));
            if mime.contains("utf-8") {
                response.set_charset(Some(&CefString::from("utf-8")));
            }
            for (name, value) in [
                ("Cache-Control", "no-store"),
                ("X-Content-Type-Options", "nosniff"),
                ("Access-Control-Allow-Origin", "*"),
            ] {
                response.set_header_by_name(
                    Some(&CefString::from(name)),
                    Some(&CefString::from(value)),
                    1,
                );
            }
            if let Some(response_length) = response_length {
                *response_length = body.len() as i64;
            }
        }

        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn read(
            &self,
            data_out: *mut u8,
            bytes_to_read: i32,
            bytes_read: Option<&mut i32>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> i32 {
            let Some(bytes_read) = bytes_read else {
                return 0;
            };
            let (_, body) = self.surrogate.payload();
            let offset = self.offset.load(Ordering::SeqCst);
            let count = body
                .len()
                .saturating_sub(offset)
                .min(bytes_to_read.max(0) as usize);
            if count == 0 || data_out.is_null() {
                *bytes_read = 0;
                return 0;
            }
            // SAFETY: CEF guarantees `data_out` has capacity for at least `bytes_to_read` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(body.as_ptr().add(offset), data_out, count);
            }
            self.offset.store(offset + count, Ordering::SeqCst);
            *bytes_read = count as i32;
            1
        }
    }
}

const MAX_YT_FILTER_BYTES: usize = 8 * 1024 * 1024;

struct YoutubeResponseFilterState {
    target: naru_browser::adblock::YoutubeFilterTarget,
    input: Vec<u8>,
    output: Vec<u8>,
    out_offset: usize,
    finalized: bool,
    overflowed: bool,
}

impl YoutubeResponseFilterState {
    fn new(target: naru_browser::adblock::YoutubeFilterTarget) -> Self {
        Self {
            target,
            input: Vec::new(),
            output: Vec::new(),
            out_offset: 0,
            finalized: false,
            overflowed: false,
        }
    }

    fn drain_slice_into(
        src: &[u8],
        offset: &mut usize,
        out_buf: &mut [u8],
    ) -> usize {
        let rem = src.len().saturating_sub(*offset);
        let n = rem.min(out_buf.len());
        if n > 0 {
            out_buf[..n].copy_from_slice(&src[*offset..*offset + n]);
            *offset += n;
        }
        n
    }

    fn step(
        &mut self,
        data_in: Option<&[u8]>,
        data_in_read: Option<&mut usize>,
        data_out: Option<&mut [u8]>,
        data_out_written: Option<&mut usize>,
    ) -> ResponseFilterStatus {
        let mut read_len = 0usize;
        let mut written_len = 0usize;

        let status = if self.overflowed {
            if self.out_offset < self.input.len() {
                if let Some(out_buf) = data_out {
                    written_len = Self::drain_slice_into(&self.input, &mut self.out_offset, out_buf);
                }
                ResponseFilterStatus::NEED_MORE_DATA
            } else {
                match data_in {
                    Some(in_buf) if !in_buf.is_empty() => {
                        if let Some(out_buf) = data_out {
                            let n = in_buf.len().min(out_buf.len());
                            out_buf[..n].copy_from_slice(&in_buf[..n]);
                            read_len = n;
                            written_len = n;
                        }
                        ResponseFilterStatus::NEED_MORE_DATA
                    }
                    _ => ResponseFilterStatus::DONE,
                }
            }
        } else if !self.finalized {
            match data_in {
                Some(in_buf) if !in_buf.is_empty() => {
                    if self.input.len().saturating_add(in_buf.len()) <= MAX_YT_FILTER_BYTES {
                        self.input.extend_from_slice(in_buf);
                        read_len = in_buf.len();
                        ResponseFilterStatus::NEED_MORE_DATA
                    } else {
                        self.overflowed = true;
                        if let Some(out_buf) = data_out {
                            if !self.input.is_empty() {
                                written_len =
                                    Self::drain_slice_into(&self.input, &mut self.out_offset, out_buf);
                            } else {
                                let n = in_buf.len().min(out_buf.len());
                                out_buf[..n].copy_from_slice(&in_buf[..n]);
                                read_len = n;
                                written_len = n;
                            }
                        }
                        ResponseFilterStatus::NEED_MORE_DATA
                    }
                }
                _ => {
                    self.finalized = true;
                    let pruned = match self.target {
                        naru_browser::adblock::YoutubeFilterTarget::PlayerJson => {
                            naru_browser::adblock::prune_youtube_player_json(&self.input)
                        }
                        naru_browser::adblock::YoutubeFilterTarget::WatchHtml => {
                            naru_browser::adblock::prune_youtube_watch_html(&self.input)
                        }
                    };
                    self.output = pruned.unwrap_or_else(|| std::mem::take(&mut self.input));
                    self.input.clear();
                    if let Some(out_buf) = data_out {
                        written_len =
                            Self::drain_slice_into(&self.output, &mut self.out_offset, out_buf);
                    }
                    if self.out_offset >= self.output.len() {
                        ResponseFilterStatus::DONE
                    } else {
                        ResponseFilterStatus::NEED_MORE_DATA
                    }
                }
            }
        } else {
            if let Some(out_buf) = data_out {
                written_len = Self::drain_slice_into(&self.output, &mut self.out_offset, out_buf);
            }
            if self.out_offset >= self.output.len() {
                ResponseFilterStatus::DONE
            } else {
                ResponseFilterStatus::NEED_MORE_DATA
            }
        };

        if let Some(r) = data_in_read {
            *r = read_len;
        }
        if let Some(w) = data_out_written {
            *w = written_len;
        }
        status
    }
}

wrap_resource_request_handler! {
    struct YoutubeFilterRequestHandler {
        target: naru_browser::adblock::YoutubeFilterTarget,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn resource_response_filter(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            response: Option<&mut Response>,
        ) -> Option<ResponseFilter> {
            let response = response?;
            if response.status() != 200 {
                return None;
            }
            let mime = CefString::from(&response.mime_type())
                .to_string()
                .to_ascii_lowercase();
            let mime_ok = match self.target {
                naru_browser::adblock::YoutubeFilterTarget::PlayerJson => mime.contains("json"),
                naru_browser::adblock::YoutubeFilterTarget::WatchHtml => mime.contains("html"),
            };
            if !mime_ok {
                return None;
            }
            Some(YoutubeResponseFilter::new(Arc::new(Mutex::new(
                YoutubeResponseFilterState::new(self.target),
            ))))
        }
    }
}

wrap_response_filter! {
    struct YoutubeResponseFilter {
        state: Arc<Mutex<YoutubeResponseFilterState>>,
    }

    impl ResponseFilter {
        fn init_filter(&self) -> ::std::os::raw::c_int {
            1
        }

        fn filter(
            &self,
            data_in: Option<&mut Vec<u8>>,
            data_in_read: Option<&mut usize>,
            data_out: Option<&mut Vec<u8>>,
            data_out_written: Option<&mut usize>,
        ) -> ResponseFilterStatus {
            let Ok(mut state) = self.state.lock() else {
                if let Some(r) = data_in_read {
                    *r = 0;
                }
                if let Some(w) = data_out_written {
                    *w = 0;
                }
                return ResponseFilterStatus::ERROR;
            };
            state.step(
                data_in.as_deref().map(Vec::as_slice),
                data_in_read,
                data_out.map(Vec::as_mut_slice),
                data_out_written,
            )
        }
    }
}

wrap_resource_request_handler! {
    struct ApiResourceRequestHandler {
        via: &'static str,
        initiator: String,
    }

    impl ResourceRequestHandler {
        // The binding's default return value is RV_CANCEL.
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn resource_handler(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            Some(respond(self.via, &self.initiator, browser, frame, request?))
        }
    }
}

wrap_request_context_handler! {
    pub struct ApiRequestContextHandler;

    impl RequestContextHandler {
        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _is_navigation: i32,
            _is_download: i32,
            request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            resource_request_handler(
                "context",
                browser,
                frame,
                request,
                request_initiator,
                disable_default_handling,
            )
        }
    }
}

wrap_request_handler! {
    pub struct ApiRequestHandler;

    impl RequestHandler {
        // Agent guard: main-frame navigations of an armed tab, each hop.
        fn on_before_browse(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let Some(browser) = browser else {
                return 0;
            };
            // A navigation without a frame is treated as a main-frame one.
            if frame.is_some_and(|frame| frame.is_main() == 0) {
                return 0;
            }
            let id = browser.identifier();
            let url = request.as_ref().map(|request| CefString::from(&request.url()).to_string()).unwrap_or_default();
            if crate::rt_engine::guard_navigation(id, &url) {
                return 1;
            }
            #[cfg(windows)]
            if request.is_some_and(|r| CefString::from(&r.method()).to_string() == "GET")
                && crate::frame::inline_media::intercept(browser, &url)
            {
                return 1;
            }
            0
        }

        // Agent guard: a link of an armed tab opened into a new tab or window
        // (modifier or middle click).
        fn on_open_urlfrom_tab(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            browser.is_some_and(|browser| {
                let url = target_url.map(CefString::to_string).unwrap_or_default();
                crate::app::block_tab_popup(browser.identifier(), &url)
            }) as i32
        }

        fn auth_credentials(
            &self,
            browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            is_proxy: ::std::os::raw::c_int,
            host: Option<&CefString>,
            port: ::std::os::raw::c_int,
            realm: Option<&CefString>,
            scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> ::std::os::raw::c_int {
            if !crate::frame::enabled() {
                return 0;
            }
            let Some(cb) = callback else {
                return 0;
            };
            let Some(browser) = browser else {
                cb.cancel();
                return 1;
            };
            // Private frame windows resolve HTTP Auth via their non-OTR topbar pane;
            // cancel any orphaned OTR browser outside a managed frame window fail-closed.
            if crate::tabs::is_off_the_record(browser)
                && crate::frame::browser_window_context(browser.identifier()).is_none()
            {
                cb.cancel();
                return 1;
            }
            let origin = origin_url.map(CefString::to_string).unwrap_or_default();
            let host_str = host.map(CefString::to_string).unwrap_or_default();
            let realm_str = realm.map(CefString::to_string).unwrap_or_default();
            let scheme_str = scheme.map(CefString::to_string).unwrap_or_default();
            i32::from(crate::frame_dialogs::enqueue_auth_dialog(
                browser.identifier(),
                &origin,
                is_proxy != 0,
                &host_str,
                port,
                &realm_str,
                &scheme_str,
                cb,
            ))
        }

        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _is_navigation: i32,
            _is_download: i32,
            request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            resource_request_handler(
                "browser",
                browser,
                frame,
                request,
                request_initiator,
                disable_default_handling,
            )
        }
    }
}

// Fallback: a request that reaches the scheme handler was not seen by either
// handler above, so its initiator is unknown and it is refused.
wrap_scheme_handler_factory! {
    struct ApiFactory;

    impl SchemeHandlerFactory {
        fn create(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            Some(respond("factory-fallback", "", None, frame, request?))
        }
    }
}

/// One of the `MAX_STATE_WAITERS` places. It is owned by the closure the shell
/// core holds, so the place is free again when the wait is answered, cancelled
/// or dropped at shutdown, whichever happens first.
struct WaiterSlot {
    id: u64,
    started: Instant,
    /// Revision the request was answered with; `None` when it was withdrawn.
    answered: Option<u64>,
}

impl WaiterSlot {
    fn acquire(id: u64) -> Option<Self> {
        let mut held = STATE_WAITERS.load(Ordering::SeqCst);
        loop {
            if held >= MAX_STATE_WAITERS {
                return None;
            }
            match STATE_WAITERS.compare_exchange(held, held + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => {
                    return Some(Self {
                        id,
                        started: Instant::now(),
                        answered: None,
                    })
                }
                Err(current) => held = current,
            }
        }
    }
}

impl Drop for WaiterSlot {
    fn drop(&mut self) {
        let held = STATE_WAITERS.fetch_sub(1, Ordering::SeqCst) - 1;
        // One line per held request: this runs on the shell core's thread.
        let outcome = match self.answered {
            Some(revision) => format!("answered revision={revision}"),
            None => String::from("withdrawn"),
        };
        log_wait(&format!(
            "#{} state wait {outcome} after {} ms (held: {held})",
            self.id,
            self.started.elapsed().as_millis()
        ));
    }
}

struct FrameWaiterSlot;

impl FrameWaiterSlot {
    fn acquire() -> Option<Self> {
        let mut held = FRAME_WAITERS.load(Ordering::SeqCst);
        loop {
            if held >= MAX_FRAME_WAITERS {
                return None;
            }
            match FRAME_WAITERS.compare_exchange(held, held + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Self),
                Err(current) => held = current,
            }
        }
    }
}

impl Drop for FrameWaiterSlot {
    fn drop(&mut self) {
        FRAME_WAITERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Withdraws a held `/v1/state` request from the shell core when the request
/// is cancelled or its handler goes away. Harmless after the wait was answered.
struct HeldWait {
    shell: Arc<ShellHandle>,
    wait_id: u64,
}

impl Drop for HeldWait {
    fn drop(&mut self) {
        self.shell.cancel_wait(self.wait_id);
    }
}

/// Status code and the `status` / `error` field of an import answer for the
/// log. Never the body: it holds the user's tabs, bookmarks and the token.
fn import_outcome(reply: &HttpReply) -> String {
    let field = serde_json::from_str::<serde_json::Value>(&reply.body)
        .ok()
        .and_then(|body| {
            let handed_out = body.get("job").is_some();
            let name = body.get("error").or_else(|| body.get("status"))?.as_str()?.to_string();
            Some(if handed_out { format!("{name} (job handed out)") } else { name })
        })
        .unwrap_or_default();
    format!("{} {field}", reply.status)
}

type SharedReply = Arc<OnceLock<Reply>>;

fn finish_action(slot: &SharedReply, callback: &Callback, cancelled: &AtomicBool, reply: Reply) {
    if !cancelled.load(Ordering::Acquire) && slot.set(reply).is_ok() {
        callback.cont();
    }
}

fn action_worker(
    name: &str,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
    action: impl FnOnce() -> Result<serde_json::Value, String> + Send + 'static,
) -> bool {
    let slot = slot.clone();
    let callback = callback.clone();
    let cancelled = cancelled.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            if !cancelled.load(Ordering::Acquire) {
                finish_action(&slot, &callback, &cancelled, Reply::local_action(action()));
            }
        })
        .is_ok()
}

fn action_reply_worker(
    name: &str,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
    action: impl FnOnce() -> Reply + Send + 'static,
) -> bool {
    let slot = slot.clone();
    let callback = callback.clone();
    let cancelled = cancelled.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            if !cancelled.load(Ordering::Acquire) {
                finish_action(&slot, &callback, &cancelled, action());
            }
        })
        .is_ok()
}

/// Runs `action` on a worker thread once the UI thread has confirmed that the
/// requesting tab or chrome pane has one of `allowed_pages`.
#[allow(clippy::too_many_arguments)]
fn start_reply_on_pages(
    browser_id: i32,
    allowed_pages: &'static [RestrictedPage],
    refusal: &'static str,
    worker: &'static str,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
    action: impl FnOnce(isize) -> Reply + Send + 'static,
) -> bool {
    let slot = slot.clone();
    let callback = callback.clone();
    let cancelled = cancelled.clone();
    crate::ui_thread::post(move || {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let owner = crate::tabs::browser(browser_id)
            .or_else(|| crate::frame::chrome_browser(browser_id))
            .filter(|browser| browser.main_frame().is_some_and(|frame| {
                let url = CefString::from(&frame.url()).to_string();
                restricted_page(&url, frame.is_main() != 0)
                    .is_some_and(|p| allowed_pages.contains(&p))
            }))
            .map(|browser| crate::tabs::window_of(&browser))
            .filter(|owner| *owner != 0);
        let Some(owner) = owner else {
            finish_action(&slot, &callback, &cancelled, Reply::refused(403, "Forbidden", refusal));
            return;
        };
        if !action_reply_worker(worker, &slot, &callback, &cancelled, move || action(owner)) {
            finish_action(&slot, &callback, &cancelled, Reply::unavailable());
        }
    })
}

/// Runs `action` on a worker thread once the UI thread has confirmed that the
/// requesting tab is a registered (or chrome frame pane) tab whose main frame still
/// shows `page`. `action` gets the tab's top-level window.
#[allow(clippy::too_many_arguments)]
fn start_reply_on_page(
    browser_id: i32,
    page: RestrictedPage,
    refusal: &'static str,
    worker: &'static str,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
    action: impl FnOnce(isize) -> Reply + Send + 'static,
) -> bool {
    let slot = slot.clone();
    let callback = callback.clone();
    let cancelled = cancelled.clone();
    crate::ui_thread::post(move || {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let owner = crate::tabs::browser(browser_id)
            .or_else(|| crate::frame::chrome_browser(browser_id))
            .filter(|browser| browser.is_valid() != 0 && !crate::frame::is_browser_closing(browser.identifier()))
            .filter(|browser| browser.main_frame().is_some_and(|frame| {
                let url = CefString::from(&frame.url()).to_string();
                restricted_page(&url, frame.is_main() != 0) == Some(page)
            }))
            .map(|browser| crate::tabs::window_of(&browser))
            .filter(|owner| *owner != 0);
        let Some(owner) = owner else {
            finish_action(&slot, &callback, &cancelled, Reply::refused(403, "Forbidden", refusal));
            return;
        };
        if !action_reply_worker(worker, &slot, &callback, &cancelled, move || action(owner)) {
            finish_action(&slot, &callback, &cancelled, Reply::unavailable());
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn start_on_page(
    browser_id: i32,
    page: RestrictedPage,
    refusal: &'static str,
    worker: &'static str,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
    action: impl FnOnce(isize) -> Result<serde_json::Value, String> + Send + 'static,
) -> bool {
    start_reply_on_page(browser_id, page, refusal, worker, slot, callback, cancelled, move |owner| {
        Reply::local_action(action(owner))
    })
}

fn handle_extensions_host_request(profile: &std::path::Path, body: &[u8]) -> Reply {
    use naru_browser::browser_extensions::{self, ExtensionApiRequest as Action};

    let action = match Action::parse(body) {
        Ok(action) => action,
        Err(error) => return Reply::refused(400, "Bad Request", &error),
    };
    let changes_shortcuts = matches!(action,
        Action::SetShortcut { .. } | Action::SetEnabled { .. } | Action::Remove { .. }
    );
    let sets_shortcut = matches!(action, Action::SetShortcut { .. });
    let mutates = !matches!(action, Action::List {} | Action::ListPinned {});
    let _guard = changes_shortcuts.then(|| {
        SHORTCUTS_LOCK.lock().unwrap_or_else(|error| error.into_inner())
    });
    let mut refusal = None;
    let result = browser_extensions::handle_parsed_request(profile, action, |id, raw, installed| {
        validate_extension_shortcut(profile, id, raw, installed).map_err(|(status, reason)| {
            refusal = Some(status);
            reason
        })
    });
    match result {
        Ok(data) => {
            if mutates {
                crate::frame::invalidate_pinned_extensions_cache();
                crate::frame::notify_revision_bump();
                crate::frame::reload_shortcuts();
            }
            Reply::local_action(Ok(data))
        }
        Err(error) if sets_shortcut && error == browser_extensions::UNSUPPORTED_ACTION => {
            Reply::error(409, "Conflict", browser_extensions::UNSUPPORTED_ACTION)
        }
        Err(error) => match refusal {
            Some(409) => Reply::refused(409, "Conflict", &error),
            _ if refusal == Some(400) || sets_shortcut => Reply::refused(400, "Bad Request", &error),
            _ => Reply::local_action(Err(error)),
        },
    }
}

fn validate_extension_shortcut(
    profile: &std::path::Path,
    id: &str,
    raw: &str,
    installed: &[naru_browser::browser_extensions::ManagedExtension],
) -> Result<(), (i32, String)> {
    use naru_browser::shortcut_store::{is_reserved_system_chord, ShortcutCommand, ShortcutStore};

    let invalid = || (400, "올바르지 않은 확장 단축키입니다.".to_owned());
    let chord = parse_extension_shortcut_chord(raw).ok_or_else(invalid)?;
    let mods = chord.modifiers;
    let parts = 1 + usize::from(mods.ctrl) + usize::from(mods.alt) + usize::from(mods.shift);
    if raw.split('+').count() != parts || raw.split('+').any(|part| part.trim().is_empty()) {
        return Err(invalid());
    }
    let same = |other: &naru_browser::shortcut_store::KeyChord| {
        crate::frame::same_accelerator_chord(&chord, other)
    };
    let reserved = extension_reserved_chords_for_profile(ShortcutCommand::OpenMiniPopup, None);
    let store = ShortcutStore::load(&profile.join("naru"))
        .map_err(|error| (409, error.to_string()))?;
    let extension_conflict = installed
        .iter()
        .filter(|extension| extension.id != id && extension.enabled)
        .any(|extension| {
            (extension.supports_action_shortcut()
                && parse_extension_shortcut_chord(&extension.user_shortcut)
                    .as_ref()
                    .is_some_and(same))
                || extension.commands.iter().any(|command| {
                    command.command_name != "_execute_action"
                        && parse_extension_shortcut_chord(&command.suggested_key)
                            .as_ref()
                            .is_some_and(same)
                })
        });
    if is_reserved_system_chord(&chord)
        || reserved.iter().any(|(_, _, other)| same(other))
        || store.bindings().values().flatten().any(same)
        || extension_conflict
    {
        return Err((409, "이미 사용 중이거나 예약된 단축키입니다.".into()));
    }
    Ok(())
}

mod host_vault_autofill {
    use super::*;
    use naru_browser::shell_core::vault::autofill_guard::{AutofillDecision, AutofillFieldKind};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{
        atomic::{AtomicI32, Ordering as AtomicOrdering},
        mpsc, Mutex,
    };
    use std::time::Duration;

    const AUTOFILL_CDP_MSG_MIN: i32 = 1_500_000_000;
    const AUTOFILL_CDP_MSG_MAX: i32 = 1_999_999_999;
    const MAX_AUTOFILL_ORIGIN_BYTES: usize = 512;
    const MAX_CDP_REPLY_BYTES: usize = 2 * 1024 * 1024;
    const CDP_TREE_TIMEOUT: Duration = Duration::from_millis(1500);

    static NEXT_AUTOFILL_CDP_MSG_ID: AtomicI32 = AtomicI32::new(AUTOFILL_CDP_MSG_MIN);

    thread_local! {
        static AUTOFILL_CDP_OBSERVERS: RefCell<HashMap<i32, cef::Registration>> =
            RefCell::new(HashMap::new());
    }

    pub(super) struct VerifyTabAutofillRequest {
        pub saved_origin: String,
        pub field_type: AutofillFieldKind,
        pub tab_id: Option<i32>,
    }

    fn has_forbidden_origin_chars(raw: &str) -> bool {
        raw.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{00AD}'
                        | '\u{0600}'..='\u{0605}'
                        | '\u{061C}'
                        | '\u{06DD}'
                        | '\u{070F}'
                        | '\u{0890}'..='\u{0891}'
                        | '\u{08E2}'
                        | '\u{180E}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{FEFF}'
                        | '\u{FFF9}'..='\u{FFFB}'
                        | '\u{110BD}'
                        | '\u{110CD}'
                        | '\u{13430}'..='\u{1343F}'
                        | '\u{1BCA0}'..='\u{1BCA3}'
                        | '\u{1D173}'..='\u{1D17A}'
                        | '\u{E0001}'
                        | '\u{E0020}'..='\u{E007F}'
                )
        })
    }

    pub(super) fn parse_verify_tab_autofill_request(
        body: &[u8],
    ) -> Result<Option<VerifyTabAutofillRequest>, String> {
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
            return Ok(None);
        };
        let Some(obj) = val.as_object() else {
            return Ok(None);
        };
        if obj.get("action").and_then(serde_json::Value::as_str) != Some("verify_tab_autofill") {
            return Ok(None);
        }
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "action" | "saved_origin" | "field_type" | "tab_id"
            ) {
                return Err("자동완성 오리진 요청 형식이 올바르지 않습니다.".to_string());
            }
        }
        let Some(saved_origin) = obj
            .get("saved_origin")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= MAX_AUTOFILL_ORIGIN_BYTES)
            .filter(|s| !has_forbidden_origin_chars(s))
        else {
            return Err("자동완성 오리진 요청 형식이 올바르지 않습니다.".to_string());
        };
        let field_type = match obj.get("field_type").and_then(serde_json::Value::as_str) {
            Some("username") => AutofillFieldKind::Username,
            Some("password") => AutofillFieldKind::Password,
            Some("totp_code") => AutofillFieldKind::TotpCode,
            Some("other") => AutofillFieldKind::Other,
            _ => return Err("자동완성 오리진 요청 형식이 올바르지 않습니다.".to_string()),
        };
        let tab_id = match obj.get("tab_id") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => {
                let Some(raw_id) = v.as_i64() else {
                    return Err("자동완성 대상 탭 ID가 올바르지 않습니다.".to_string());
                };
                let Ok(tid) = i32::try_from(raw_id) else {
                    return Err("자동완성 대상 탭 ID가 올바르지 않습니다.".to_string());
                };
                if tid <= 0 {
                    return Err("자동완성 대상 탭 ID가 올바르지 않습니다.".to_string());
                }
                Some(tid)
            }
        };

        Ok(Some(VerifyTabAutofillRequest {
            saved_origin: saved_origin.to_owned(),
            field_type,
            tab_id,
        }))
    }

    fn next_cdp_message_id() -> i32 {
        let mut cur = NEXT_AUTOFILL_CDP_MSG_ID.load(AtomicOrdering::Acquire);
        loop {
            let next = if cur >= AUTOFILL_CDP_MSG_MAX {
                AUTOFILL_CDP_MSG_MIN
            } else {
                cur + 1
            };
            match NEXT_AUTOFILL_CDP_MSG_ID.compare_exchange_weak(
                cur,
                next,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            ) {
                Ok(_) => return cur,
                Err(actual) => cur = actual,
            }
        }
    }

    fn remove_autofill_observer(message_id: i32) {
        AUTOFILL_CDP_OBSERVERS.with(|map| {
            let _ = map.borrow_mut().remove(&message_id);
        });
    }

    struct ObserverCleanupGuard(Option<i32>);

    impl Drop for ObserverCleanupGuard {
        fn drop(&mut self) {
            if let Some(msg_id) = self.0.take() {
                crate::ui_thread::post(move || remove_autofill_observer(msg_id));
            }
        }
    }

    cef::wrap_dev_tools_message_observer! {
        struct AutofillFrameTreeObserver {
            message_id: i32,
            completed: Arc<AtomicBool>,
            tx: Arc<Mutex<Option<mpsc::SyncSender<Option<serde_json::Value>>>>>,
        }

        impl DevToolsMessageObserver {
            fn on_dev_tools_message(
                &self,
                _browser: Option<&mut cef::Browser>,
                message: Option<&[u8]>,
            ) -> i32 {
                if self.completed.load(AtomicOrdering::Acquire) {
                    return 0;
                }
                let bytes = message.unwrap_or_default();
                if bytes.is_empty() || bytes.len() > MAX_CDP_REPLY_BYTES {
                    return 0;
                }
                let Ok(raw) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                    return 0;
                };
                if raw["id"].as_i64() != Some(i64::from(self.message_id)) {
                    return 0;
                }
                self.completed.store(true, AtomicOrdering::Release);
                let outcome = if raw.get("error").is_some() {
                    None
                } else {
                    Some(
                        raw.get("result")
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({})),
                    )
                };
                if let Ok(mut guard) = self.tx.lock() {
                    if let Some(sender) = guard.take() {
                        let _ = sender.try_send(outcome);
                    }
                }
                1
            }

            fn on_dev_tools_agent_detached(&self, _browser: Option<&mut cef::Browser>) {
                self.completed.store(true, AtomicOrdering::Release);
                if let Ok(mut guard) = self.tx.lock() {
                    if let Some(sender) = guard.take() {
                        let _ = sender.try_send(None);
                    }
                }
            }
        }
    }

    pub(super) fn start_verify_tab_autofill(
        browser_id: i32,
        req: VerifyTabAutofillRequest,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let slot = slot.clone();
        let callback = callback.clone();
        let cancelled = cancelled.clone();
        crate::ui_thread::post(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let owner = crate::tabs::browser(browser_id)
                .filter(|browser| {
                    browser.main_frame().is_some_and(|frame| {
                        let url = CefString::from(&frame.url()).to_string();
                        restricted_page(&url, frame.is_main() != 0) == Some(RestrictedPage::Vault)
                    })
                })
                .map(|browser| crate::tabs::window_of(&browser))
                .filter(|owner| *owner != 0);
            let Some(owner) = owner else {
                finish_action(
                    &slot,
                    &callback,
                    &cancelled,
                    Reply::refused(403, "Forbidden", "Vault를 연 나루 창을 찾을 수 없습니다."),
                );
                return;
            };

            let target_browser_id = match req.tab_id {
                Some(tid) if tid != browser_id && !crate::tabs::is_known_off_the_record(tid) => {
                    Some(tid)
                }
                Some(_) => None,
                None => crate::tabs::with_focus(|focus| focus.last_page.get(&owner).copied()),
            };

            let target_browser = target_browser_id
                .and_then(crate::tabs::browser)
                .filter(|b| b.is_valid() != 0 && !crate::tabs::is_off_the_record(b))
                .filter(|b| crate::tabs::window_of(b) == owner)
                .filter(|b| {
                    b.main_frame().is_some_and(|frame| {
                        let main_url = CefString::from(&frame.url()).to_string();
                        !crate::tabs::is_naru_page(&main_url)
                            && !main_url.starts_with("chrome-extension://")
                            && !main_url.starts_with("devtools://")
                    })
                });

            let target_frame = target_browser.as_ref().and_then(|browser| {
                browser
                    .focused_frame()
                    .filter(|frame| frame.is_valid() != 0)
                    .or_else(|| browser.main_frame().filter(|frame| frame.is_valid() != 0))
            });

            let snapshot = target_frame
                .as_ref()
                .map(|frame| crate::autofill_frame::inspect_cef_frame(frame, req.field_type));

            let mut cdp_wait: Option<(
                ObserverCleanupGuard,
                mpsc::Receiver<Option<serde_json::Value>>,
            )> = None;
            if snapshot
                .as_ref()
                .is_some_and(|snap| snap.chain_result.is_ok())
            {
                if let Some(host) = target_browser.as_ref().and_then(|b| b.host()) {
                    let msg_id = next_cdp_message_id();
                    let (tx, rx) = mpsc::sync_channel::<Option<serde_json::Value>>(1);
                    let mut observer = AutofillFrameTreeObserver::new(
                        msg_id,
                        Arc::new(AtomicBool::new(false)),
                        Arc::new(Mutex::new(Some(tx))),
                    );
                    if let Some(registration) =
                        host.add_dev_tools_message_observer(Some(&mut observer))
                    {
                        AUTOFILL_CDP_OBSERVERS.with(|map| {
                            map.borrow_mut().insert(msg_id, registration);
                        });
                        let payload = serde_json::json!({
                            "id": msg_id,
                            "method": "Page.getFrameTree",
                            "params": {},
                        })
                        .to_string();
                        if host.send_dev_tools_message(Some(payload.as_bytes())) == 1 {
                            cdp_wait = Some((ObserverCleanupGuard(Some(msg_id)), rx));
                        } else {
                            remove_autofill_observer(msg_id);
                        }
                    }
                }
            }

            if !action_worker("naru-vault", &slot, &callback, &cancelled, move || {
                let cdp_result = match cdp_wait {
                    Some((_cleanup, rx)) => rx.recv_timeout(CDP_TREE_TIMEOUT).ok().flatten(),
                    None => None,
                };

                let decision = match snapshot {
                    Some(ref snap) => crate::autofill_frame::verify_host_and_cdp_autofill(
                        &req.saved_origin,
                        snap,
                        cdp_result.as_ref(),
                    ),
                    None => AutofillDecision::DenyOriginMismatch,
                };

                let lock_reply = naru_browser::shell_core::vault::handle_request(
                    &config::get().profile_dir,
                    owner,
                    br#"{"action":"lock_status"}"#,
                )?;
                let lock_state = lock_reply
                    .get("lock")
                    .and_then(|lock| lock.get("state"))
                    .and_then(serde_json::Value::as_str);
                let vault_locked = match lock_state {
                    Some("locked") => true,
                    Some("unlocked") | Some("uninitialized") => false,
                    _ => return Err("Vault 잠금 상태를 확인하지 못했습니다.".to_string()),
                };

                let allowed = !vault_locked && decision == AutofillDecision::Allow;
                Ok(serde_json::json!({
                    "ok": true,
                    "allowed": allowed,
                    "decision": decision.as_code(),
                    "vaultLocked": vault_locked,
                    "verifiedBy": "cef_frame_and_cdp_origin",
                }))
            }) {
                finish_action(&slot, &callback, &cancelled, Reply::unavailable());
            }
        })
    }

    fn resolve_target_browser_id(
        vault_browser_id: i32,
        explicit_tab_id: Option<i32>,
        owner: isize,
    ) -> Option<i32> {
        match explicit_tab_id {
            Some(tid) if tid != vault_browser_id && !crate::tabs::is_known_off_the_record(tid) => {
                Some(tid)
            }
            Some(_) => None,
            None => crate::tabs::with_focus(|focus| focus.last_page.get(&owner).copied()),
        }
    }

    fn find_target_web_browser(
        target_browser_id: Option<i32>,
        owner: isize,
    ) -> Option<cef::Browser> {
        target_browser_id
            .and_then(crate::tabs::browser)
            .filter(|b| b.is_valid() != 0 && !crate::tabs::is_off_the_record(b))
            .filter(|b| crate::tabs::window_of(b) == owner)
            .filter(|b| {
                b.main_frame().is_some_and(|frame| {
                    let main_url = CefString::from(&frame.url()).to_string();
                    !crate::tabs::is_naru_page(&main_url)
                        && !main_url.starts_with("chrome-extension://")
                        && !main_url.starts_with("devtools://")
                })
            })
    }

    pub(super) fn fetch_cdp_frame_tree(target_id: i32, owner: isize) -> Option<serde_json::Value> {
        let driver = CefAutofillDriver {
            profile_dir: config::get().profile_dir.clone(),
            target_browser_id: Some(target_id),
            owner,
            saved_origin: String::new(),
        };
        <CefAutofillDriver as crate::autofill_inject::AutofillInjectDriver>::cdp_get_frame_tree(
            &driver,
        )
    }

    pub(super) fn checkout_host_autofill_secret(
        profile_dir: &std::path::Path,
        entry_name: &str,
        saved_origin: &str,
        field_type: AutofillFieldKind,
        now_secs: u64,
        now: std::time::Instant,
    ) -> Result<naru_browser::shell_core::vault::Secret, String> {
        if field_type == AutofillFieldKind::TotpCode {
            if saved_origin.is_empty() {
                return Err("TOTP 자동완성에 필요한 저장된 오리진이 비어 있습니다.".to_owned());
            }
            return naru_browser::shell_core::vault::checkout_live_totp_for_host(
                profile_dir,
                entry_name,
                saved_origin,
                now_secs,
            );
        }
        if field_type.is_card() {
            if saved_origin.is_empty() {
                return Err("결제 카드 자동완성에 필요한 가맹점 오리진이 비어 있습니다.".to_owned());
            }
            return naru_browser::shell_core::vault::checkout_card_field_for_host_autofill(
                profile_dir,
                entry_name,
                saved_origin,
                field_type,
                now_secs,
                now,
            );
        }
        naru_browser::shell_core::vault::checkout_secret_for_host_autofill(
            profile_dir,
            entry_name,
            field_type,
            now,
        )
    }

    struct CefAutofillDriver {
        profile_dir: std::path::PathBuf,
        target_browser_id: Option<i32>,
        owner: isize,
        saved_origin: String,
    }

    impl CefAutofillDriver {
        fn send_cdp_zeroizing<F>(
            &self,
            build_payload: F,
        ) -> Result<Option<serde_json::Value>, String>
        where
            F: FnOnce(i32) -> Result<crate::autofill_inject::ZeroizingUtf8, String>
                + Send
                + 'static,
        {
            let Some(target_id) = self.target_browser_id else {
                return Ok(None);
            };
            let owner = self.owner;
            let msg_id = next_cdp_message_id();
            let (tx, rx) = mpsc::sync_channel::<Option<serde_json::Value>>(1);
            let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

            crate::ui_thread::post(move || {
                let Some(target_browser) = find_target_web_browser(Some(target_id), owner) else {
                    let _ = init_tx.send(Ok(()));
                    return;
                };
                let Some(host) = target_browser.host() else {
                    let _ = init_tx.send(Ok(()));
                    return;
                };
                let payload = match build_payload(msg_id) {
                    Ok(payload) => payload,
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };
                let mut observer = AutofillFrameTreeObserver::new(
                    msg_id,
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(Mutex::new(Some(tx))),
                );
                let Some(registration) =
                    host.add_dev_tools_message_observer(Some(&mut observer))
                else {
                    drop(payload);
                    let _ = init_tx.send(Ok(()));
                    return;
                };
                AUTOFILL_CDP_OBSERVERS.with(|map| {
                    map.borrow_mut().insert(msg_id, registration);
                });
                let sent = host.send_dev_tools_message(Some(payload.as_bytes())) == 1;
                drop(payload);
                if !sent {
                    remove_autofill_observer(msg_id);
                    let _ = init_tx.send(Err("CDP 명령 전송에 실패했습니다.".to_owned()));
                } else {
                    let _ = init_tx.send(Ok(()));
                }
            });

            match init_rx.recv_timeout(CDP_TREE_TIMEOUT) {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let _guard = ObserverCleanupGuard(Some(msg_id));
                    return Err(err);
                }
                Err(_) => {
                    let _guard = ObserverCleanupGuard(Some(msg_id));
                    return Ok(None);
                }
            }
            let _guard = ObserverCleanupGuard(Some(msg_id));
            Ok(rx.recv_timeout(CDP_TREE_TIMEOUT).ok().flatten())
        }
    }

    impl crate::autofill_inject::AutofillInjectDriver for CefAutofillDriver {
        fn owner_hwnd(&self) -> isize {
            self.owner
        }

        fn lookup_origin_binding(
            &self,
            entry_name: &str,
        ) -> Result<Option<crate::autofill_inject::EntryOriginBinding>, String> {
            let store = naru_browser::shell_core::vault::health::load_origins(&self.profile_dir)?;
            Ok(store.bindings.get(entry_name).map(|binding| {
                crate::autofill_inject::EntryOriginBinding {
                    origin: binding.origin.clone(),
                    username_label: binding.username_label.clone(),
                }
            }))
        }

        fn lookup_card_policy(
            &self,
            card_id: &str,
        ) -> Result<Option<crate::autofill_inject::CardAutofillPolicy>, String> {
            let store = naru_browser::shell_core::vault::payment_policy::load_payment_policy(
                &self.profile_dir,
            )?;
            Ok(store.cards.get(card_id).map(|card| {
                crate::autofill_inject::CardAutofillPolicy {
                    card_id: card.card_id.clone(),
                    label: card.label.clone(),
                    last4: card.last4.clone(),
                    exp_month: card.exp_month,
                    exp_year: card.exp_year,
                    allowed_merchants: card.allowed_merchants.clone(),
                    enabled: card.enabled,
                }
            }))
        }

        fn snapshot_focused_frame(
            &self,
            field_type: AutofillFieldKind,
        ) -> Option<crate::autofill_frame::HostCefFrameSnapshot> {
            let target_id = self.target_browser_id?;
            let owner = self.owner;
            let (tx, rx) =
                mpsc::sync_channel::<Option<crate::autofill_frame::HostCefFrameSnapshot>>(1);
            crate::ui_thread::post(move || {
                let snap = find_target_web_browser(Some(target_id), owner).and_then(|browser| {
                    let frame = browser
                        .focused_frame()
                        .filter(|f| f.is_valid() != 0)
                        .or_else(|| browser.main_frame().filter(|f| f.is_valid() != 0))?;
                    Some(crate::autofill_frame::inspect_cef_frame(&frame, field_type))
                });
                let _ = tx.send(snap);
            });
            rx.recv_timeout(CDP_TREE_TIMEOUT).ok().flatten()
        }

        fn cdp_get_frame_tree(&self) -> Option<serde_json::Value> {
            self.send_cdp_zeroizing(|msg_id| {
                let raw = serde_json::json!({
                    "id": msg_id,
                    "method": "Page.getFrameTree",
                    "params": {}
                })
                .to_string();
                Ok(crate::autofill_inject::ZeroizingUtf8::from_bytes(
                    raw.into_bytes(),
                ))
            })
            .ok()
            .flatten()
        }

        fn cdp_eval_focused_element(&self, _expression: &str) -> Option<serde_json::Value> {
            // Fail closed: live host probes must provide an explicit main frame ID for isolated-world execution.
            None
        }

        fn cdp_eval_focused_element_in_frame(
            &self,
            frame_id: &str,
            expression: &str,
        ) -> Option<serde_json::Value> {
            if frame_id.is_empty() {
                return None;
            }
            let fid = frame_id.to_owned();
            let world_reply = self
                .send_cdp_zeroizing(move |msg_id| {
                    let value = crate::autofill_inject::build_cdp_create_isolated_world_payload(
                        msg_id as u64,
                        &fid,
                    );
                    Ok(crate::autofill_inject::ZeroizingUtf8::from_bytes(
                        value.to_string().into_bytes(),
                    ))
                })
                .ok()
                .flatten()?;
            let context_id = world_reply
                .get("executionContextId")
                .and_then(serde_json::Value::as_i64)?;

            let expr = expression.to_owned();
            self.send_cdp_zeroizing(move |msg_id| {
                let value = if expr == crate::autofill_inject::FOCUSED_ELEMENT_PROBE_JS {
                    crate::autofill_inject::build_cdp_eval_probe_in_world_payload(
                        msg_id as u64,
                        Some(context_id),
                    )
                } else {
                    serde_json::json!({
                        "id": msg_id,
                        "method": "Runtime.evaluate",
                        "params": {
                            "expression": expr,
                            "contextId": context_id,
                            "returnByValue": true,
                            "awaitPromise": false,
                            "userGesture": false
                        }
                    })
                };
                Ok(crate::autofill_inject::ZeroizingUtf8::from_bytes(
                    value.to_string().into_bytes(),
                ))
            })
            .ok()
            .flatten()
        }

        fn focus_target_before_insert(&self) -> Result<(), String> {
            let Some(target_id) = self.target_browser_id else {
                return Err("자동완성 대상 탭을 찾을 수 없습니다.".to_owned());
            };
            let owner = self.owner;
            let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
            crate::ui_thread::post(move || {
                let res = match find_target_web_browser(Some(target_id), owner)
                    .and_then(|browser| browser.host())
                {
                    Some(host) => {
                        host.set_focus(1);
                        Ok(())
                    }
                    None => Err("자동완성 대상 탭 창을 활성화하지 못했습니다.".to_owned()),
                };
                let _ = tx.send(res);
            });
            rx.recv_timeout(CDP_TREE_TIMEOUT)
                .unwrap_or_else(|_| Err("대상 탭 포커스 전환 시간이 초과되었습니다.".to_owned()))
        }

        fn cdp_insert_text(&self, text_utf8: &[u8]) -> Result<(), String> {
            let text_guard =
                crate::autofill_inject::ZeroizingUtf8::from_bytes(text_utf8.to_vec());
            let reply = self.send_cdp_zeroizing(move |msg_id| {
                let built = crate::autofill_inject::build_cdp_insert_text_payload(
                    msg_id as u64,
                    text_guard.as_bytes(),
                );
                drop(text_guard);
                built
            })?;
            match reply {
                Some(v) if v.get("error").is_none() => Ok(()),
                _ => Err("입력란에 값을 채우지 못했습니다.".to_owned()),
            }
        }

        fn checkout_secret(
            &self,
            entry_name: &str,
            field_type: AutofillFieldKind,
        ) -> Result<naru_browser::shell_core::vault::Secret, String> {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "시스템 시각을 확인할 수 없습니다.".to_owned())?
                .as_secs();
            checkout_host_autofill_secret(
                &self.profile_dir,
                entry_name,
                &self.saved_origin,
                field_type,
                now_secs,
                std::time::Instant::now(),
            )
        }

        fn is_vault_locked(&self) -> Result<bool, String> {
            let lock_reply = naru_browser::shell_core::vault::handle_request(
                &self.profile_dir,
                0,
                br#"{"action":"lock_status"}"#,
            )?;
            match lock_reply
                .get("lock")
                .and_then(|lock| lock.get("state"))
                .and_then(serde_json::Value::as_str)
            {
                Some("locked") => Ok(true),
                Some("unlocked") | Some("uninitialized") => Ok(false),
                _ => Err("Vault 잠금 상태를 확인하지 못했습니다.".to_owned()),
            }
        }
    }

    pub(super) fn start_fill_focused_field(
        browser_id: i32,
        req: crate::autofill_inject::FillFocusedFieldRequest,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let slot = slot.clone();
        let callback = callback.clone();
        let cancelled = cancelled.clone();
        crate::ui_thread::post(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let owner = crate::tabs::browser(browser_id)
                .filter(|browser| {
                    browser.main_frame().is_some_and(|frame| {
                        let url = CefString::from(&frame.url()).to_string();
                        restricted_page(&url, frame.is_main() != 0) == Some(RestrictedPage::Vault)
                    })
                })
                .map(|browser| crate::tabs::window_of(&browser))
                .filter(|owner| *owner != 0);
            let Some(owner) = owner else {
                finish_action(
                    &slot,
                    &callback,
                    &cancelled,
                    Reply::refused(403, "Forbidden", "Vault를 연 나루 창을 찾을 수 없습니다."),
                );
                return;
            };

            let target_browser_id = resolve_target_browser_id(browser_id, req.tab_id, owner);
            if !action_worker("naru-vault", &slot, &callback, &cancelled, move || {
                let driver = CefAutofillDriver {
                    profile_dir: config::get().profile_dir.clone(),
                    target_browser_id,
                    owner,
                    saved_origin: req.saved_origin.clone(),
                };
                let outcome =
                    crate::autofill_inject::verify_and_fill_focused_field(&req, &driver)?;
                Ok(outcome.to_json_value())
            }) {
                finish_action(&slot, &callback, &cancelled, Reply::unavailable());
            }
        })
    }

    pub(super) fn start_inspect_tab_passkey_context(
        browser_id: i32,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let slot = slot.clone();
        let callback = callback.clone();
        let cancelled = cancelled.clone();
        crate::ui_thread::post(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let owner = crate::tabs::browser(browser_id)
                .filter(|browser| {
                    browser.main_frame().is_some_and(|frame| {
                        let url = CefString::from(&frame.url()).to_string();
                        restricted_page(&url, frame.is_main() != 0) == Some(RestrictedPage::Vault)
                    })
                })
                .map(|browser| crate::tabs::window_of(&browser))
                .filter(|owner| *owner != 0);
            let Some(owner) = owner else {
                finish_action(
                    &slot,
                    &callback,
                    &cancelled,
                    Reply::refused(403, "Forbidden", "Vault를 연 나루 창을 찾을 수 없습니다."),
                );
                return;
            };

            let target_browser_id = resolve_target_browser_id(browser_id, None, owner);
            let (url, title, is_private) =
                if let Some(target) = find_target_web_browser(target_browser_id, owner) {
                    let u = target
                        .main_frame()
                        .map(|frame| CefString::from(&frame.url()).to_string())
                        .unwrap_or_default();
                    let priv_flag = crate::tabs::is_off_the_record(&target);
                    (u, String::new(), priv_flag)
                } else {
                    crate::frame::active_web_tab_url_for_caller(browser_id).unwrap_or_default()
                };

            let body = if url.is_empty() && !is_private {
                serde_json::json!({
                    "ok": true,
                    "supported": false,
                    "origin": "",
                    "rpId": "",
                    "title": "",
                    "reason": "현재 창에서 활성 웹 탭을 찾을 수 없습니다.",
                })
            } else {
                match crate::webauthn_relay::derive_passkey_tab_context(&url, is_private) {
                    Ok((origin, rp_id)) => serde_json::json!({
                        "ok": true,
                        "supported": true,
                        "origin": origin,
                        "rpId": rp_id,
                        "title": title,
                        "reason": "",
                    }),
                    Err(reason) => serde_json::json!({
                        "ok": true,
                        "supported": false,
                        "origin": "",
                        "rpId": "",
                        "title": title,
                        "reason": reason,
                    }),
                }
            };
            finish_action(&slot, &callback, &cancelled, Reply::new(200, "OK", body.to_string()));
        })
    }

    pub(super) fn start_relay_tab_webauthn(
        browser_id: i32,
        action: crate::webauthn_relay::RelayWebAuthnAction,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let slot = slot.clone();
        let callback = callback.clone();
        let cancelled = cancelled.clone();
        crate::ui_thread::post(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let owner = crate::tabs::browser(browser_id)
                .filter(|browser| {
                    browser.is_valid() != 0
                        && !crate::frame::is_browser_closing(browser.identifier())
                })
                .filter(|browser| {
                    browser.main_frame().is_some_and(|frame| {
                        frame.is_valid() != 0
                            && frame.is_main() != 0
                            && restricted_page(&CefString::from(&frame.url()).to_string(), true)
                                == Some(RestrictedPage::Vault)
                    })
                })
                .map(|browser| crate::tabs::window_of(&browser))
                .filter(|owner| *owner != 0);
            let Some(owner) = owner else {
                finish_action(
                    &slot,
                    &callback,
                    &cancelled,
                    Reply::refused(403, "Forbidden", "Vault를 연 나루 창을 찾을 수 없습니다."),
                );
                return;
            };

            let explicit_tab_id = action.tab_id();
            let (tab_url, is_private) = if let Some(tid) = explicit_tab_id {
                if tid == browser_id || crate::tabs::is_known_off_the_record(tid) {
                    (String::new(), crate::tabs::is_known_off_the_record(tid))
                } else if let Some(target) = crate::tabs::browser(tid)
                    .filter(|b| {
                        b.is_valid() != 0 && !crate::frame::is_browser_closing(b.identifier())
                    })
                    .filter(|b| crate::tabs::window_of(b) == owner)
                {
                    let priv_flag = crate::tabs::is_off_the_record(&target);
                    let main_url = target
                        .main_frame()
                        .filter(|frame| frame.is_valid() != 0)
                        .map(|frame| CefString::from(&frame.url()).to_string())
                        .unwrap_or_default();
                    let is_internal = crate::tabs::is_naru_page(&main_url)
                        || main_url.starts_with("chrome-extension://")
                        || main_url.starts_with("devtools://");
                    if is_internal {
                        (String::new(), priv_flag)
                    } else {
                        (main_url, priv_flag)
                    }
                } else {
                    (String::new(), false)
                }
            } else {
                let target_browser_id = resolve_target_browser_id(browser_id, None, owner);
                if let Some(target) = find_target_web_browser(target_browser_id, owner)
                    .filter(|b| !crate::frame::is_browser_closing(b.identifier()))
                {
                    let u = target
                        .main_frame()
                        .filter(|frame| frame.is_valid() != 0)
                        .map(|frame| CefString::from(&frame.url()).to_string())
                        .unwrap_or_default();
                    let priv_flag = crate::tabs::is_off_the_record(&target);
                    (u, priv_flag)
                } else {
                    let (u, _, priv_flag) =
                        crate::frame::active_web_tab_url_for_caller(browser_id).unwrap_or_default();
                    (u, priv_flag)
                }
            };

            let ctx = crate::webauthn_relay::ActiveTabWebAuthnContext {
                tab_url,
                is_private,
                owner_hwnd: owner,
            };

            if !action_worker("naru-vault", &slot, &callback, &cancelled, move || {
                let lock_reply = naru_browser::shell_core::vault::handle_request(
                    &config::get().profile_dir,
                    owner,
                    br#"{"action":"lock_status"}"#,
                )?;
                match lock_reply
                    .get("lock")
                    .and_then(|lock| lock.get("state"))
                    .and_then(serde_json::Value::as_str)
                {
                    Some("locked") => {
                        return Err(
                            "Vault가 잠겨 있습니다. 마스터 비밀번호 또는 Windows Hello로 잠금을 해제해 주세요."
                                .to_owned(),
                        );
                    }
                    Some("unlocked") | Some("uninitialized") => {}
                    _ => return Err("Vault 잠금 상태를 확인하지 못했습니다.".to_owned()),
                }

                invalidate_vault_summary_cache();
                let res = match action {
                    crate::webauthn_relay::RelayWebAuthnAction::Create(req) => {
                        crate::webauthn_relay::execute_relay_webauthn_create(
                            &config::get().profile_dir,
                            &ctx,
                            &req,
                        )
                    }
                    crate::webauthn_relay::RelayWebAuthnAction::Get(req) => {
                        crate::webauthn_relay::execute_relay_webauthn_get(
                            &config::get().profile_dir,
                            &ctx,
                            &req,
                        )
                    }
                };
                invalidate_vault_summary_cache();
                res
            }) {
                finish_action(&slot, &callback, &cancelled, Reply::unavailable());
            }
        })
    }
}

pub(crate) mod host_page_translate {
    use super::*;
    use crate::page_translate_cdp::{
        build_cdp_create_isolated_world_payload, build_cdp_eval_in_world_payload,
        is_page_translatable_for_menu, parse_page_translate_request, validate_translatable_url,
        PageTranslateAction, PageTranslateCdpDriver, PageTranslateStateRegistry,
        PageTranslateTabSnapshot, CDP_EVAL_TIMEOUT,
    };
    use naru_browser::shell_core::page_translate::{
        translate_batch_with_model, TranslateBatchRequest, TranslateBatchResponse,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{
        atomic::{AtomicI32, Ordering as AtomicOrdering},
        mpsc, Mutex, OnceLock,
    };

    const TRANSLATE_CDP_MSG_MIN: i32 = 1_250_000_000;
    const TRANSLATE_CDP_MSG_MAX: i32 = 1_499_999_999;
    const MAX_TRANSLATE_CDP_REPLY_BYTES: usize = 16 * 1024 * 1024;

    static NEXT_TRANSLATE_CDP_MSG_ID: AtomicI32 = AtomicI32::new(TRANSLATE_CDP_MSG_MIN);
    static TRANSLATE_REGISTRY: OnceLock<PageTranslateStateRegistry> = OnceLock::new();

    thread_local! {
        static TRANSLATE_CDP_OBSERVERS: RefCell<HashMap<i32, cef::Registration>> =
            RefCell::new(HashMap::new());
    }

    fn registry() -> &'static PageTranslateStateRegistry {
        TRANSLATE_REGISTRY.get_or_init(PageTranslateStateRegistry::new)
    }

    fn next_cdp_message_id() -> i32 {
        let mut cur = NEXT_TRANSLATE_CDP_MSG_ID.load(AtomicOrdering::Acquire);
        loop {
            let next = if cur >= TRANSLATE_CDP_MSG_MAX {
                TRANSLATE_CDP_MSG_MIN
            } else {
                cur + 1
            };
            match NEXT_TRANSLATE_CDP_MSG_ID.compare_exchange_weak(
                cur,
                next,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            ) {
                Ok(_) => return cur,
                Err(actual) => cur = actual,
            }
        }
    }

    fn remove_translate_observer(message_id: i32) {
        TRANSLATE_CDP_OBSERVERS.with(|map| {
            let _ = map.borrow_mut().remove(&message_id);
        });
    }

    struct TranslateObserverCleanupGuard(Option<i32>);

    impl Drop for TranslateObserverCleanupGuard {
        fn drop(&mut self) {
            if let Some(msg_id) = self.0.take() {
                crate::ui_thread::post(move || remove_translate_observer(msg_id));
            }
        }
    }

    cef::wrap_dev_tools_message_observer! {
        struct PageTranslateCdpObserver {
            message_id: i32,
            completed: Arc<AtomicBool>,
            tx: Arc<Mutex<Option<mpsc::SyncSender<Option<serde_json::Value>>>>>,
        }

        impl DevToolsMessageObserver {
            fn on_dev_tools_message(
                &self,
                _browser: Option<&mut cef::Browser>,
                message: Option<&[u8]>,
            ) -> i32 {
                if self.completed.load(AtomicOrdering::Acquire) {
                    return 0;
                }
                let bytes = message.unwrap_or_default();
                if bytes.is_empty() || bytes.len() > MAX_TRANSLATE_CDP_REPLY_BYTES {
                    return 0;
                }
                let Ok(raw) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                    return 0;
                };
                if raw["id"].as_i64() != Some(i64::from(self.message_id)) {
                    return 0;
                }
                self.completed.store(true, AtomicOrdering::Release);
                // Preserve top-level `error` for `parse_cdp_eval_result` ContextDestroyed retries,
                // otherwise unwrap `result` containing `{ result: { value }, exceptionDetails }`.
                let outcome = if raw.get("error").is_some() {
                    Some(raw)
                } else {
                    Some(
                        raw.get("result")
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({})),
                    )
                };
                if let Ok(mut guard) = self.tx.lock() {
                    if let Some(sender) = guard.take() {
                        let _ = sender.try_send(outcome);
                    }
                }
                1
            }

            fn on_dev_tools_agent_detached(&self, _browser: Option<&mut cef::Browser>) {
                self.completed.store(true, AtomicOrdering::Release);
                if let Ok(mut guard) = self.tx.lock() {
                    if let Some(sender) = guard.take() {
                        let _ = sender.try_send(None);
                    }
                }
            }
        }
    }

    struct CefPageTranslateDriver {
        shell: Option<Arc<naru_browser::shell_core::ShellHandle>>,
        owner_window: isize,
        panel_browser_id: Option<i32>,
        cancelled: Option<Arc<AtomicBool>>,
    }

    impl CefPageTranslateDriver {
        fn send_cdp(
            &self,
            browser_id: i32,
            build_payload: impl FnOnce(i32) -> serde_json::Value + Send + 'static,
        ) -> Option<serde_json::Value> {
            let owner_window = self.owner_window;
            let panel_browser_id = self.panel_browser_id;
            let msg_id = next_cdp_message_id();
            let (tx, rx) = mpsc::sync_channel::<Option<serde_json::Value>>(1);
            let (init_tx, init_rx) = mpsc::sync_channel::<bool>(1);

            crate::ui_thread::post(move || {
                let target = crate::tabs::browser(browser_id)
                    .filter(|b| b.is_valid() != 0 && !crate::tabs::is_off_the_record(b))
                    .filter(|b| Some(b.identifier()) != panel_browser_id)
                    .filter(|b| owner_window == 0 || crate::tabs::window_of(b) == owner_window);
                let Some(host) = target.and_then(|b| b.host()) else {
                    let _ = init_tx.send(false);
                    return;
                };
                let mut observer = PageTranslateCdpObserver::new(
                    msg_id,
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(Mutex::new(Some(tx))),
                );
                let Some(registration) =
                    host.add_dev_tools_message_observer(Some(&mut observer))
                else {
                    let _ = init_tx.send(false);
                    return;
                };
                TRANSLATE_CDP_OBSERVERS.with(|map| {
                    map.borrow_mut().insert(msg_id, registration);
                });
                let payload = build_payload(msg_id).to_string();
                let sent = host.send_dev_tools_message(Some(payload.as_bytes())) == 1;
                if !sent {
                    remove_translate_observer(msg_id);
                }
                let _ = init_tx.send(sent);
            });

            if init_rx.recv_timeout(CDP_EVAL_TIMEOUT).ok() != Some(true) {
                let _guard = TranslateObserverCleanupGuard(Some(msg_id));
                return None;
            }
            let _guard = TranslateObserverCleanupGuard(Some(msg_id));
            rx.recv_timeout(CDP_EVAL_TIMEOUT).ok().flatten()
        }
    }

    impl PageTranslateCdpDriver for CefPageTranslateDriver {
        fn snapshot_main_frame(&self, tab_id: Option<i32>) -> Option<PageTranslateTabSnapshot> {
            let owner_window = self.owner_window;
            let panel_browser_id = self.panel_browser_id;
            let (tx, rx) = mpsc::sync_channel::<Option<(i32, String, bool)>>(1);

            crate::ui_thread::post(move || {
                let resolved_id = match tab_id {
                    Some(tid) => Some(tid),
                    None if owner_window != 0 => crate::frame::active_content_browser_for_hwnd(owner_window)
                        .map(|b| b.identifier())
                        .or_else(|| crate::tabs::with_focus(|focus| focus.last_page.get(&owner_window).copied())),
                    None => None,
                };
                let snap = resolved_id
                    .filter(|&tid| Some(tid) != panel_browser_id)
                    .filter(|&tid| !crate::tabs::is_known_off_the_record(tid))
                    .and_then(crate::tabs::browser)
                    .filter(|b| b.is_valid() != 0 && !crate::tabs::is_off_the_record(b))
                    .filter(|b| owner_window == 0 || crate::tabs::window_of(b) == owner_window)
                    .and_then(|b| {
                        let frame = b.main_frame().filter(|f| f.is_valid() != 0)?;
                        let url = CefString::from(&frame.url()).to_string();
                        if crate::tabs::is_naru_page(&url)
                            || !is_page_translatable_for_menu(&url, false)
                        {
                            return None;
                        }
                        Some((b.identifier(), url, false))
                    });
                let _ = tx.send(snap);
            });

            let (browser_id, cef_url, is_off_the_record) =
                rx.recv_timeout(CDP_EVAL_TIMEOUT).ok().flatten()?;
            let tree = self.send_cdp(browser_id, |msg_id| {
                serde_json::json!({
                    "id": msg_id,
                    "method": "Page.getFrameTree",
                    "params": {}
                })
            })?;
            let frame_obj = tree.get("frameTree")?.get("frame")?;
            let main_frame_id = frame_obj.get("id")?.as_str()?.trim().to_owned();
            if main_frame_id.is_empty() {
                return None;
            }
            let cdp_url = frame_obj.get("url")?.as_str()?;
            // Cross-verify CEF main-frame URL against CDP frame tree URL (exact origin & normalized URL).
            let cef_norm = validate_translatable_url(&cef_url).ok()?;
            let cdp_norm = validate_translatable_url(cdp_url).ok()?;
            if cef_norm != cdp_norm {
                return None;
            }
            Some(PageTranslateTabSnapshot {
                browser_id,
                main_frame_id,
                main_frame_url: cef_url,
                is_off_the_record,
            })
        }

        fn cdp_create_isolated_world(&self, browser_id: i32, frame_id: &str) -> Option<i64> {
            if frame_id.is_empty() {
                return None;
            }
            let fid = frame_id.to_owned();
            let reply = self.send_cdp(browser_id, move |msg_id| {
                build_cdp_create_isolated_world_payload(msg_id as u64, &fid)
            })?;
            if reply.get("error").is_some() {
                return None;
            }
            reply.get("executionContextId").and_then(serde_json::Value::as_i64)
        }

        fn cdp_eval_in_world(
            &self,
            browser_id: i32,
            context_id: i64,
            expr: &str,
        ) -> Option<serde_json::Value> {
            let expression = expr.to_owned();
            self.send_cdp(browser_id, move |msg_id| {
                build_cdp_eval_in_world_payload(msg_id as u64, context_id, &expression)
            })
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        }

        fn translate_batch(
            &self,
            req: &TranslateBatchRequest,
        ) -> Result<TranslateBatchResponse, String> {
            if self.is_cancelled() {
                return Err("페이지 번역이 취소되었습니다.".into());
            }
            let Some(shell) = &self.shell else {
                return Err("번역에 사용할 나루 AI 코어가 아직 준비되지 않았습니다.".into());
            };
            let cancel = naru_browser::agent_rt::clock::CancelToken::new();
            let Some(cancelled_flag) = self.cancelled.as_ref() else {
                let model = shell.translation_model(cancel)?;
                return translate_batch_with_model(req, &model);
            };
            let stop = std::sync::Mutex::new(false);
            let wake = std::sync::Condvar::new();
            std::thread::scope(|scope| {
                struct WatcherStopGuard<'a>(&'a std::sync::Mutex<bool>, &'a std::sync::Condvar);
                impl Drop for WatcherStopGuard<'_> {
                    fn drop(&mut self) {
                        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                        self.1.notify_one();
                    }
                }
                scope.spawn(|| {
                    let mut guard = stop.lock().unwrap_or_else(|e| e.into_inner());
                    while !*guard {
                        if cancelled_flag.load(Ordering::Acquire) {
                            cancel.cancel(naru_browser::agent_rt::clock::CancelReason::Abort);
                            break;
                        }
                        let (next_guard, _) = wake
                            .wait_timeout(guard, std::time::Duration::from_millis(25))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = next_guard;
                    }
                });
                let _stop_guard = WatcherStopGuard(&stop, &wake);
                match shell.translation_model(cancel.clone()) {
                    Ok(model) => translate_batch_with_model(req, &model),
                    Err(err) => Err(err),
                }
            })
        }
    }

    pub(crate) fn clear_tab(browser_id: i32) {
        if let Some(reg) = TRANSLATE_REGISTRY.get() {
            reg.clear_tab(browser_id);
        }
    }

    pub(crate) fn can_restore(browser: &cef::Browser) -> bool {
        if browser.is_valid() == 0 || crate::tabs::is_off_the_record(browser) {
            return false;
        }
        let browser_id = browser.identifier();
        let Some(reg) = TRANSLATE_REGISTRY.get() else {
            return false;
        };
        let Some(snap) = reg.get_snapshot(browser_id) else {
            return false;
        };
        let Some(frame) = browser.main_frame().filter(|f| f.is_valid() != 0 && f.is_main() != 0)
        else {
            return false;
        };
        let url = CefString::from(&frame.url()).to_string();
        reg.can_restore_on_page(browser_id, &snap.main_frame_id, &url, false)
    }

    pub(crate) fn start_from_menu(browser: &cef::Browser, action: PageTranslateAction) {
        if browser.is_valid() == 0 || crate::tabs::is_off_the_record(browser) {
            return;
        }
        let owner_window = crate::tabs::window_of(browser);
        let Some(shell) = super::shell() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("naru-page-translate-menu".into())
            .spawn(move || {
                let driver = CefPageTranslateDriver {
                    shell: Some(shell),
                    owner_window,
                    panel_browser_id: None,
                    cancelled: None,
                };
                let _ = registry().execute_action(&action, &driver);
            });
    }

    pub(super) fn start_page_translate(
        browser_id: i32,
        body: Vec<u8>,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let cancelled_for_driver = cancelled.clone();
        start_on_page(
            browser_id,
            RestrictedPage::SidePanel,
            "나루 옆 패널 창을 찾을 수 없습니다.",
            "naru-page-translate",
            slot,
            callback,
            cancelled,
            move |owner_window| {
                let action = parse_page_translate_request(&body)?;
                let driver = CefPageTranslateDriver {
                    shell: super::shell(),
                    owner_window,
                    panel_browser_id: Some(browser_id),
                    cancelled: Some(cancelled_for_driver),
                };
                Ok(registry().execute_action(&action, &driver).to_json_value())
            },
        )
    }
}

mod host_payment_policy {
    use super::*;
    use naru_browser::shell_core::vault::{
        self,
        autofill_guard::{AutofillDecision, AutofillFieldKind},
        payment_policy,
    };
    use std::collections::BTreeMap;

    #[derive(Clone)]
    pub(super) struct StagedCheckoutApproval {
        pub(super) profile_dir: std::path::PathBuf,
        pub(super) owner: isize,
        pub(super) card_id: String,
        pub(super) card_label: String,
        pub(super) last4: String,
        pub(super) merchant_origin: String,
        pub(super) amount_minor: u64,
        pub(super) currency: String,
        pub(super) lock_epoch: u64,
        pub(super) expires_at: Instant,
    }

    static STAGED_CHECKOUT_APPROVALS: OnceLock<Mutex<BTreeMap<String, StagedCheckoutApproval>>> =
        OnceLock::new();

    fn staged_map() -> &'static Mutex<BTreeMap<String, StagedCheckoutApproval>> {
        STAGED_CHECKOUT_APPROVALS.get_or_init(|| Mutex::new(BTreeMap::new()))
    }

    fn prune_expired_approvals(map: &mut BTreeMap<String, StagedCheckoutApproval>, now: Instant) {
        map.retain(|_, v| v.expires_at > now);
    }

    pub(super) fn stage_checkout_approval(
        checkout_id: String,
        approval: StagedCheckoutApproval,
        now: Instant,
    ) {
        let mut map = staged_map()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_expired_approvals(&mut map, now);
        if map.len() >= 64 && !map.contains_key(&checkout_id) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                let _ = map.remove(&oldest_key);
            }
        }
        map.insert(checkout_id, approval);
    }

    fn sanitize_modal_text(raw: &str, max_chars: usize) -> String {
        let mut out = String::new();
        let mut prev_space = false;
        for ch in raw.chars() {
            if ch.is_control()
                || matches!(
                    ch,
                    '\u{200E}'
                        | '\u{200F}'
                        | '\u{061C}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{E0000}'..='\u{E007F}'
                )
            {
                if !prev_space && !out.is_empty() {
                    out.push(' ');
                    prev_space = true;
                }
                continue;
            }
            if ch.is_whitespace() {
                if !prev_space && !out.is_empty() {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                prev_space = false;
                out.push(ch);
            }
            if out.chars().count() >= max_chars {
                break;
            }
        }
        out.trim().to_owned()
    }

    #[cfg(windows)]
    fn confirm_checkout_native(
        owner_hwnd: isize,
        staged: &StagedCheckoutApproval,
        checkout_id: &str,
    ) -> Result<bool, String> {
        use std::ffi::c_void;

        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(
                owner: *mut c_void,
                text: *const u16,
                caption: *const u16,
                flags: u32,
            ) -> i32;
        }

        const MB_YESNO: u32 = 0x0000_0004;
        const MB_ICONWARNING: u32 = 0x0000_0030;
        const MB_DEFBUTTON2: u32 = 0x0000_0100;
        const MB_SETFOREGROUND: u32 = 0x0001_0000;
        const IDYES: i32 = 6;

        if owner_hwnd == 0 {
            return Err("결제 승인 확인 창 핸들을 확인할 수 없습니다.".to_owned());
        }
        let origin = sanitize_modal_text(&staged.merchant_origin, 160);
        let card_label = sanitize_modal_text(&staged.card_label, 64);
        let last4 = sanitize_modal_text(&staged.last4, 8);
        let currency = sanitize_modal_text(&staged.currency, 12);
        let cid = sanitize_modal_text(checkout_id, 64);
        let card_display = if last4.is_empty() {
            card_label
        } else if card_label.is_empty() {
            format!("****-{last4}")
        } else {
            format!("{card_label} (****-{last4})")
        };
        let message = format!(
            "가맹점: {origin}\n카드: {card_display}\n금액: {} {currency}\n요청 ID: {cid}\n\n이 거래의 결제 승인을 원장에 기록할까요?\n(취소하려면 '아니오'를 누르세요. 기본 선택: 아니오)",
            staged.amount_minor
        );
        let text_u16: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let caption_u16: Vec<u16> = "나루 결제 승인 확인".encode_utf16().chain(Some(0)).collect();
        let clicked = unsafe {
            MessageBoxW(
                owner_hwnd as *mut c_void,
                text_u16.as_ptr(),
                caption_u16.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
            )
        };
        if clicked == 0 {
            return Err("네이티브 결제 승인 확인 창을 표시하지 못했습니다.".to_owned());
        }
        Ok(clicked == IDYES)
    }

    #[cfg(not(windows))]
    fn confirm_checkout_native(
        _owner_hwnd: isize,
        _staged: &StagedCheckoutApproval,
        _checkout_id: &str,
    ) -> Result<bool, String> {
        Err("이 플랫폼에서는 네이티브 결제 승인 확인 창을 지원하지 않습니다.".to_owned())
    }

    pub(super) fn consume_and_verify_checkout_approval(
        profile_dir: &std::path::Path,
        owner: isize,
        body: &[u8],
        current_lock_epoch: u64,
        now: Instant,
    ) -> Result<(String, StagedCheckoutApproval, bool), String> {
        let parsed: serde_json::Value = serde_json::from_slice(body)
            .map_err(|_| "결제 확인 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
        let js_approved = parsed
            .get("approved")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| "결제 확인 요청에 approved 불리언 값이 필요합니다.".to_owned())?;
        let req_obj = parsed
            .get("request")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| "결제 확인 request 객체가 필요합니다.".to_owned())?;
        let checkout_id = req_obj
            .get("checkout_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "checkout_id가 필요합니다.".to_owned())?;
        let card_id = req_obj
            .get("card_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "card_id가 필요합니다.".to_owned())?;
        let raw_origin = req_obj
            .get("merchant_origin")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "merchant_origin이 필요합니다.".to_owned())?;
        let amount_minor = req_obj
            .get("amount_minor")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "amount_minor가 필요합니다.".to_owned())?;
        let currency = req_obj
            .get("currency")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "currency가 필요합니다.".to_owned())?;
        let canonical_origin = payment_policy::canonicalize_https_origin(raw_origin)?;

        let staged = {
            let mut map = staged_map()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            prune_expired_approvals(&mut map, now);
            map.remove(checkout_id)
        };
        let Some(staged) = staged else {
            return Err("사전 호스트 결제 게이트(evaluate_checkout_gate) 승인이 없거나 만료되었습니다.".to_owned());
        };
        if staged.profile_dir != profile_dir
            || staged.owner != owner
            || staged.lock_epoch != current_lock_epoch
            || staged.card_id != card_id
            || staged.merchant_origin != canonical_origin
            || staged.amount_minor != amount_minor
            || staged.currency != currency
        {
            return Err("호스트 결제 게이트 컨텍스트 또는 Vault 잠금 에포크가 일치하지 않아 차단되었습니다.".to_owned());
        }
        Ok((checkout_id.to_owned(), staged, js_approved))
    }

    pub(super) fn execute_confirm_checkout_with<NowFn, EpochFn, ConfirmFn>(
        profile_dir: &std::path::Path,
        owner: isize,
        body: &[u8],
        now_fn: NowFn,
        lock_epoch_fn: EpochFn,
        confirm_fn: ConfirmFn,
    ) -> Result<serde_json::Value, String>
    where
        NowFn: Fn() -> Instant,
        EpochFn: Fn(&std::path::Path) -> u64,
        ConfirmFn: FnOnce(isize, &StagedCheckoutApproval, &str) -> Result<bool, String>,
    {
        let start_now = now_fn();
        vault::ensure_unlocked_if_enrolled(profile_dir, start_now)?;
        let pre_epoch = lock_epoch_fn(profile_dir);
        let (checkout_id, staged, js_approved) =
            consume_and_verify_checkout_approval(profile_dir, owner, body, pre_epoch, start_now)?;

        let host_approved = if js_approved {
            let confirmed = confirm_fn(owner, &staged, &checkout_id)?;
            let post_now = now_fn();
            if post_now > staged.expires_at {
                return Err("결제 승인 확인 유효 시간이 만료되어 승인을 기록하지 않았습니다.".to_owned());
            }
            vault::ensure_unlocked_if_enrolled(profile_dir, post_now)?;
            if lock_epoch_fn(profile_dir) != staged.lock_epoch {
                return Err("결제 승인 확인 도중 Vault 잠금 상태가 변경되어 승인을 기록하지 않았습니다.".to_owned());
            }
            confirmed
        } else {
            false
        };

        let canonical_body = serde_json::to_vec(&serde_json::json!({
            "action": "confirm_checkout",
            "request": {
                "checkout_id": checkout_id,
                "card_id": staged.card_id,
                "merchant_origin": staged.merchant_origin,
                "amount_minor": staged.amount_minor,
                "currency": staged.currency,
            },
            "approved": host_approved,
        }))
        .map_err(|_| "결제 확인 요청을 인코딩하지 못했습니다.".to_owned())?;

        payment_policy::handle_request(profile_dir, &canonical_body)
    }

    pub(super) fn start_payment_policy(
        browser_id: i32,
        body: Vec<u8>,
        slot: &SharedReply,
        callback: &Callback,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        let action_name = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("action")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();

        if action_name == "confirm_checkout" {
            return start_on_page(
                browser_id,
                RestrictedPage::Vault,
                "Vault를 연 나루 창을 찾을 수 없습니다.",
                "naru-payment-policy",
                slot,
                callback,
                cancelled,
                move |owner| {
                    let profile_dir = config::get().profile_dir.clone();
                    execute_confirm_checkout_with(
                        &profile_dir,
                        owner,
                        &body,
                        Instant::now,
                        vault::profile_lock_epoch,
                        confirm_checkout_native,
                    )
                },
            );
        }

        if action_name != "evaluate_checkout_gate" {
            return start_on_page(
                browser_id,
                RestrictedPage::Vault,
                "Vault를 연 나루 창을 찾을 수 없습니다.",
                "naru-payment-policy",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    let profile_dir = config::get().profile_dir.clone();
                    vault::ensure_unlocked_if_enrolled(&profile_dir, Instant::now())?;
                    let reply = payment_policy::handle_request(&profile_dir, &body)?;
                    if action_name == "delete_card" {
                        vault::card_vault::delete_card_secret(&profile_dir)?;
                    }
                    Ok(reply)
                },
            );
        }

        let slot = slot.clone();
        let callback = callback.clone();
        let cancelled = cancelled.clone();
        crate::ui_thread::post(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let owner = crate::tabs::browser(browser_id)
                .filter(|browser| {
                    browser.main_frame().is_some_and(|frame| {
                        let url = CefString::from(&frame.url()).to_string();
                        restricted_page(&url, frame.is_main() != 0) == Some(RestrictedPage::Vault)
                    })
                })
                .map(|browser| crate::tabs::window_of(&browser))
                .filter(|owner| *owner != 0);
            let Some(owner) = owner else {
                finish_action(
                    &slot,
                    &callback,
                    &cancelled,
                    Reply::refused(403, "Forbidden", "Vault를 연 나루 창을 찾을 수 없습니다."),
                );
                return;
            };

            let parsed_req = match serde_json::from_slice::<serde_json::Value>(&body) {
                Ok(v) => v,
                Err(_) => {
                    finish_action(
                        &slot,
                        &callback,
                        &cancelled,
                        Reply::local_action(Err("결제 게이트 JSON 요청을 해석하지 못했습니다.".to_owned())),
                    );
                    return;
                }
            };

            let explicit_tab_id = match parsed_req.get("tab_id") {
                None | Some(serde_json::Value::Null) => None,
                Some(v) => {
                    let Some(tid) = v
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|id| *id > 0)
                    else {
                        finish_action(
                            &slot,
                            &callback,
                            &cancelled,
                            Reply::local_action(Err("유효하지 않은 대상 tab_id입니다.".to_owned())),
                        );
                        return;
                    };
                    if tid == browser_id || crate::tabs::is_known_off_the_record(tid) {
                        finish_action(
                            &slot,
                            &callback,
                            &cancelled,
                            Reply::local_action(Err("결제 게이트 대상 탭을 사용할 수 없습니다.".to_owned())),
                        );
                        return;
                    }
                    Some(tid)
                }
            };

            let user_activation_trusted = match parsed_req.get("user_activation_trusted") {
                Some(serde_json::Value::Bool(b)) => *b,
                None => false,
                _ => {
                    finish_action(
                        &slot,
                        &callback,
                        &cancelled,
                        Reply::local_action(Err("user_activation_trusted는 불리언이어야 합니다.".to_owned())),
                    );
                    return;
                }
            };

            let target_id = match explicit_tab_id {
                Some(tid) => Some(tid),
                None => crate::frame::active_content_browser_for_hwnd(owner)
                    .map(|b| b.identifier())
                    .or_else(|| crate::tabs::with_focus(|focus| focus.last_page.get(&owner).copied())),
            };
            let target_browser = target_id
                .and_then(crate::tabs::browser)
                .filter(|b| b.is_valid() != 0 && crate::tabs::window_of(b) == owner);
            let target_is_otr = target_browser
                .as_ref()
                .is_some_and(crate::tabs::is_off_the_record);

            let frame_snapshot = target_browser
                .as_ref()
                .filter(|b| !crate::tabs::is_off_the_record(b))
                .and_then(|browser| {
                    let main_ok = browser.main_frame().is_some_and(|f| {
                        let main_url = CefString::from(&f.url()).to_string();
                        !crate::tabs::is_naru_page(&main_url)
                            && !main_url.starts_with("chrome-extension://")
                            && !main_url.starts_with("devtools://")
                    });
                    if !main_ok {
                        return None;
                    }
                    browser
                        .focused_frame()
                        .filter(|f| f.is_valid() != 0)
                        .or_else(|| browser.main_frame().filter(|f| f.is_valid() != 0))
                        .map(|f| crate::autofill_frame::inspect_cef_frame(&f, AutofillFieldKind::Other))
                });
            let cdp_target_id = target_browser
                .as_ref()
                .filter(|b| !crate::tabs::is_off_the_record(b))
                .map(|b| b.identifier());

            if !action_worker("naru-payment-policy", &slot, &callback, &cancelled, move || {
                let profile_dir = config::get().profile_dir.clone();
                vault::ensure_unlocked_if_enrolled(&profile_dir, Instant::now())?;

                let mut obj = serde_json::from_slice::<serde_json::Value>(&body)
                    .map_err(|_| "결제 게이트 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
                if let Some(map) = obj.as_object_mut() {
                    let _ = map.remove("action");
                    let _ = map.remove("tab_id");
                    let _ = map.remove("user_activation_trusted");
                }
                let clean_body = serde_json::to_vec(&obj)
                    .map_err(|_| "결제 게이트 요청을 인코딩하지 못했습니다.".to_owned())?;

                let cdp_tree = cdp_target_id.and_then(|tid| {
                    host_vault_autofill::fetch_cdp_frame_tree(tid, owner)
                });
                let (page_origin, ancestors, target_is_main, target_sandboxed_opaque) =
                    match frame_snapshot {
                        Some(ref snap) => {
                            let cdp_decision = crate::autofill_frame::verify_host_and_cdp_autofill(
                                &snap.target_url,
                                snap,
                                cdp_tree.as_ref(),
                            );
                            if cdp_tree.is_none()
                                || cdp_decision != AutofillDecision::Allow
                                || !snap.target_is_main
                                || snap.frame_ids_top_to_target.len() != 1
                            {
                                (snap.target_url.clone(), Vec::new(), false, true)
                            } else if let Ok(ref chain) = snap.chain_result {
                                (
                                    snap.target_url.clone(),
                                    chain.ancestors_top_to_target.clone(),
                                    chain.target_is_main,
                                    chain.target_sandboxed_opaque,
                                )
                            } else {
                                (snap.target_url.clone(), Vec::new(), false, true)
                            }
                        }
                        None => (String::new(), Vec::new(), false, true),
                    };

                let ctx = crate::payment_guard::parse_checkout_context_json(
                    &clean_body,
                    &page_origin,
                    ancestors,
                    target_is_main,
                    target_sandboxed_opaque,
                    user_activation_trusted,
                    target_is_otr,
                )?;
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| "시스템 시계를 확인할 수 없습니다.".to_owned())?
                    .as_secs();
                let (now_year, now_month, now_day) =
                    payment_policy::unix_secs_to_year_month_day(now_secs as i64);
                let ym = format!("{now_year:04}-{now_month:02}");
                let ymd = format!("{now_year:04}-{now_month:02}-{now_day:02}");

                let store = payment_policy::load_payment_policy(&profile_dir)?;
                let cards: Vec<crate::payment_guard::PaymentCardSnapshot> = store
                    .cards
                    .values()
                    .map(|card| crate::payment_guard::PaymentCardSnapshot {
                        card_id: card.card_id.clone(),
                        label: card.label.clone(),
                        last4: card.last4.clone(),
                        exp_month: card.exp_month,
                        exp_year: card.exp_year,
                        currency: card.currency.clone(),
                        per_tx_limit_minor: card.per_tx_limit_minor,
                        daily_limit_minor: card.daily_limit_minor,
                        monthly_limit_minor: card.monthly_limit_minor,
                        daily_spent_minor: store.ledger.daily_spent_for(&card.card_id, &ymd),
                        monthly_spent_minor: store.ledger.monthly_spent_for(&card.card_id, &ym),
                        allowed_merchants: card.allowed_merchants.clone(),
                        enabled: card.enabled,
                    })
                    .collect();

                let decision = crate::payment_guard::evaluate_payment_checkout_gate_with_ledger(
                    &cards,
                    &ctx,
                    &store.seen_checkout_ids,
                    store.ledger.entries.len(),
                    now_year,
                    now_month,
                );
                if let crate::payment_guard::PaymentGuardDecision::RequireExplicitUserApproval {
                    ref checkout_id,
                    ref card_id,
                    ref merchant_origin,
                    amount_minor,
                    ref currency,
                    ..
                } = decision
                {
                    let now_inst = Instant::now();
                    let card_meta = store.cards.get(card_id);
                    stage_checkout_approval(
                        checkout_id.clone(),
                        StagedCheckoutApproval {
                            profile_dir: profile_dir.clone(),
                            owner,
                            card_id: card_id.clone(),
                            card_label: card_meta.map(|c| c.label.clone()).unwrap_or_default(),
                            last4: card_meta.map(|c| c.last4.clone()).unwrap_or_default(),
                            merchant_origin: merchant_origin.clone(),
                            amount_minor,
                            currency: currency.clone(),
                            lock_epoch: vault::profile_lock_epoch(&profile_dir),
                            expires_at: now_inst
                                + Duration::from_secs(payment_policy::APPROVAL_TTL_SECS),
                        },
                        now_inst,
                    );
                }
                Ok(serde_json::json!({
                    "ok": true,
                    "result": crate::payment_guard::decision_to_json(&decision),
                }))
            }) {
                finish_action(&slot, &callback, &cancelled, Reply::unavailable());
            }
        })
    }
}

fn is_oversized_sync_import_action(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|v| {
            matches!(
                v.get("action").and_then(serde_json::Value::as_str),
                Some("import_sync_envelope" | "import_workspace_sync_envelope" | "import_dek_transfer")
            )
        })
}

fn start_vault(
    browser_id: i32,
    body: Vec<u8>,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    crate::tabs::update_clipboard_taint_with_seq(
        naru_browser::ai::claude_image::clipboard_sequence_number(),
        true,
    );
    if body.len() > crate::autofill_inject::MAX_FILL_REQUEST_BYTES {
        if is_oversized_sync_import_action(&body) {
            return start_on_page(
                browser_id,
                RestrictedPage::Vault,
                "Vault를 연 나루 창을 찾을 수 없습니다.",
                "naru-vault",
                slot,
                callback,
                cancelled,
                move |owner| {
                    invalidate_vault_summary_cache();
                    let res = naru_browser::shell_core::vault::handle_request(
                        &config::get().profile_dir,
                        owner,
                        &body,
                    );
                    invalidate_vault_summary_cache();
                    res
                },
            );
        }
        if body.len() <= crate::webauthn_relay::MAX_RELAY_WEBAUTHN_REQUEST_BYTES {
            match crate::webauthn_relay::parse_relay_webauthn_request(&body) {
                Ok(Some(relay_action)) => {
                    return host_vault_autofill::start_relay_tab_webauthn(
                        browser_id,
                        relay_action,
                        slot,
                        callback,
                        cancelled,
                    );
                }
                Err(err) => {
                    return start_on_page(
                        browser_id,
                        RestrictedPage::Vault,
                        "Vault를 연 나루 창을 찾을 수 없습니다.",
                        "naru-vault",
                        slot,
                        callback,
                        cancelled,
                        move |_owner| Err(err),
                    );
                }
                Ok(None) => {}
            }
        }
        return start_on_page(
            browser_id,
            RestrictedPage::Vault,
            "Vault를 연 나루 창을 찾을 수 없습니다.",
            "naru-vault",
            slot,
            callback,
            cancelled,
            move |_owner| Err("Vault 요청 크기가 허용 한도를 넘었습니다.".into()),
        );
    }
    match host_vault_autofill::parse_verify_tab_autofill_request(&body) {
        Ok(Some(req)) => {
            host_vault_autofill::start_verify_tab_autofill(browser_id, req, slot, callback, cancelled)
        }
        Ok(None) => match crate::autofill_inject::parse_fill_focused_field_request(&body) {
            Ok(Some(fill_req)) => host_vault_autofill::start_fill_focused_field(
                browser_id, fill_req, slot, callback, cancelled,
            ),
            Ok(None) => match crate::webauthn_relay::parse_relay_webauthn_request(&body) {
                Ok(Some(relay_action)) => host_vault_autofill::start_relay_tab_webauthn(
                    browser_id,
                    relay_action,
                    slot,
                    callback,
                    cancelled,
                ),
                Ok(None) => {
                    if serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v.get("action")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        })
                        .as_deref()
                        == Some("inspect_tab_passkey_context")
                    {
                        return host_vault_autofill::start_inspect_tab_passkey_context(
                            browser_id,
                            slot,
                            callback,
                            cancelled,
                        );
                    }
                    start_on_page(
                        browser_id,
                        RestrictedPage::Vault,
                        "Vault를 연 나루 창을 찾을 수 없습니다.",
                        "naru-vault",
                        slot,
                        callback,
                        cancelled,
                        move |owner| {
                            invalidate_vault_summary_cache();
                            let res = naru_browser::shell_core::vault::handle_request(
                                &config::get().profile_dir,
                                owner,
                                &body,
                            );
                            invalidate_vault_summary_cache();
                            res
                        },
                    )
                }
                Err(err) => start_on_page(
                    browser_id,
                    RestrictedPage::Vault,
                    "Vault를 연 나루 창을 찾을 수 없습니다.",
                    "naru-vault",
                    slot,
                    callback,
                    cancelled,
                    move |_owner| Err(err),
                ),
            },
            Err(err) => start_on_page(
                browser_id,
                RestrictedPage::Vault,
                "Vault를 연 나루 창을 찾을 수 없습니다.",
                "naru-vault",
                slot,
                callback,
                cancelled,
                move |_owner| Err(err),
            ),
        },
        Err(err) => start_on_page(
            browser_id,
            RestrictedPage::Vault,
            "Vault를 연 나루 창을 찾을 수 없습니다.",
            "naru-vault",
            slot,
            callback,
            cancelled,
            move |_owner| Err(err),
        ),
    }
}

fn start_startup_settings(
    browser_id: i32,
    frame_id: String,
    request: crate::startup::SettingsRequest,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    let slot = slot.clone();
    let callback = callback.clone();
    let cancelled = cancelled.clone();
    crate::ui_thread::post(move || {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        // The live tab registry excludes private tabs. The originating main
        // frame must still be valid and on the exact settings page.
        let context = crate::tabs::browser(browser_id)
            .filter(|browser| browser.is_valid() != 0)
            .filter(|browser| browser.main_frame().is_some_and(|frame| {
                frame.is_valid() != 0
                    && frame.is_main() != 0
                    && CefString::from(&frame.identifier()).to_string() == frame_id
                    && restricted_page(&CefString::from(&frame.url()).to_string(), true)
                        == Some(RestrictedPage::StartupSettings)
            }))
            .and_then(|browser| browser.host())
            .and_then(|host| host.request_context());
        let reply = match context {
            Some(context) => Reply::local_action(crate::startup::settings(&context, request)),
            None => Reply::refused(403, "Forbidden", STARTUP_SETTINGS_REFUSED),
        };
        finish_action(&slot, &callback, &cancelled, reply);
    })
}

/// The arguments of a profile launch: the profile folder and the built-in
/// extension of this process. Nothing from the page reaches them; the folder
/// is the default profile or a listed named profile
/// (`profile_family::handle_request`).
fn profile_launch_args(folder: &std::path::Path, extension: &std::path::Path) -> Vec<std::ffi::OsString> {
    let arg = |name: &str, path: &std::path::Path| {
        let mut value = std::ffi::OsString::from(name);
        value.push(path.as_os_str());
        value
    };
    vec![arg("--profile=", folder), arg("--naru-extension=", extension)]
}

/// Starts this Naru binary on `folder`. When that profile already runs, its
/// process singleton takes the command line and opens a new window
/// (`app.rs`, `on_already_running_app_relaunch`); this new process then ends.
fn launch_profile(folder: &std::path::Path) -> Result<(), String> {
    const NOT_STARTED: &str = "프로필 창을 열지 못했습니다. 잠시 뒤 다시 시도해 주세요.";
    let exe = std::env::current_exe().map_err(|_| NOT_STARTED.to_owned())?;
    let started = std::process::Command::new(exe)
        .args(profile_launch_args(folder, &config::get().shell_extension_dir))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match started {
        Ok(child) => {
            log_line(&format!("profiles: started pid={}", child.id()));
            Ok(())
        }
        Err(error) => {
            log_line(&format!("profiles: not started: {}", error.kind()));
            Err(NOT_STARTED.into())
        }
    }
}

/// The plain text of a docx/pptx/xlsx/hwpx upload (`name` is the raw,
/// percent-encoded `X-Naru-File-Name`), for review in the settings page.
/// The bytes are dropped here; nothing is staged, attached or stored.
fn project_document_text(name: &str, bytes: Vec<u8>) -> Result<serde_json::Value, String> {
    use naru_browser::file_attach::{convert_upload, Conversion};
    match convert_upload(name, false, bytes) {
        (_, Conversion::AsIs) => Err("Word(.docx), PowerPoint(.pptx), Excel(.xlsx), 한글(.hwpx) 문서를 선택해 주세요.".into()),
        (_, Conversion::Refused(reason)) => Err(reason),
        (text, _) if text.len() > PROJECT_DOCUMENT_TEXT_LIMIT => {
            Err("문서에서 추출한 본문이 256 KiB를 넘습니다. 필요한 부분을 더 짧은 문서에 저장해 주세요.".into())
        }
        (text, _) => match String::from_utf8(text) {
            Ok(text) if text.trim().is_empty() => Err("문서에서 읽을 수 있는 글이 없습니다.".into()),
            Ok(text) => Ok(serde_json::json!({ "ok": true, "text": text })),
            Err(_) => Err("문서를 읽지 못했습니다. 파일이 손상되었을 수 있습니다.".into()),
        },
    }
}

fn start_default_apps(
    browser_id: i32,
    body: Vec<u8>,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    start_on_page(
        browser_id,
        RestrictedPage::Settings,
        "설정 화면을 연 나루 창을 찾을 수 없습니다.",
        "naru-default-apps",
        slot,
        callback,
        cancelled,
        move |owner| crate::default_apps::handle_request(&body, |uri| crate::default_apps::open_settings(owner, uri)),
    )
}

struct InFlightGuard(&'static AtomicBool);

impl InFlightGuard {
    fn try_acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn start_update_check(
    browser_id: i32,
    body: Vec<u8>,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> Option<Reply> {
    let Some(in_flight) = InFlightGuard::try_acquire(&UPDATE_CHECK_IN_FLIGHT) else {
        return Some(Reply::refused(
            429,
            "Too Many Requests",
            "이미 업데이트 확인이 진행 중입니다. 잠시 후 다시 시도해 주세요.",
        ));
    };
    let started = start_on_page(
        browser_id,
        RestrictedPage::Settings,
        "설정 화면을 연 나루 창을 찾을 수 없습니다.",
        "naru-update-check",
        slot,
        callback,
        cancelled,
        move |_owner| {
            let _guard = in_flight;
            naru_browser::update_check::handle_update_request(
                &body,
                naru_browser::update_check::COMPILE_TIME_MANIFEST_URL,
                env!("CARGO_PKG_VERSION"),
            )
        },
    );
    if started { None } else { Some(Reply::unavailable()) }
}

fn start_diagnostics(
    browser_id: i32,
    body: Vec<u8>,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> Option<Reply> {
    let Some(in_flight) = InFlightGuard::try_acquire(&DIAGNOSTICS_IN_FLIGHT) else {
        return Some(Reply::refused(
            429,
            "Too Many Requests",
            "이미 브라우저 진단이 진행 중입니다. 잠시 후 다시 시도해 주세요.",
        ));
    };
    let started = start_on_page(
        browser_id,
        RestrictedPage::Settings,
        "설정 화면을 연 나루 창을 찾을 수 없습니다.",
        "naru-diagnostics",
        slot,
        callback,
        cancelled,
        move |_owner| {
            let _guard = in_flight;
            let cfg = config::get();
            let exe_path = std::env::current_exe().ok();
            let exe_dir = exe_path.as_deref().and_then(|p| p.parent());
            let posture = if crate::sandbox_active() {
                naru_browser::diagnostics::SandboxPosture::HostEnabled
            } else {
                naru_browser::diagnostics::SandboxPosture::HostDisabled
            };
            let ctx = naru_browser::diagnostics::DiagnosticsContext {
                profile_dir: &cfg.profile_dir,
                exe_dir,
                current_version: env!("CARGO_PKG_VERSION"),
                sandbox_posture: posture,
                is_debug_build: cfg!(debug_assertions),
                require_signed_binaries: naru_browser::integrity::EXPECTED_PUBLISHER_SHA256.is_some(),
            };
            naru_browser::diagnostics::handle_diagnostics_request(&body, &ctx)
        },
    );
    if started { None } else { Some(Reply::unavailable()) }
}

fn start_profiles(
    browser_id: i32,
    body: Vec<u8>,
    slot: &SharedReply,
    callback: &Callback,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    start_on_page(
        browser_id,
        RestrictedPage::Profiles,
        "프로필 화면을 연 나루 창을 찾을 수 없습니다.",
        "naru-profiles",
        slot,
        callback,
        cancelled,
        move |_owner| {
            naru_browser::profile_family::handle_request(&config::get().profile_dir, &body, launch_profile)
        },
    )
}

/// Answers `request` now (`Some`) or leaves it to the shell core, which sets
/// `slot` and continues `callback` from its own thread (`None`).
fn start(
    id: u64,
    plan: Plan,
    slot: &SharedReply,
    held: &Mutex<Option<HeldWait>>,
    cancelled: &Arc<AtomicBool>,
    callback: Option<&mut Callback>,
) -> Option<Reply> {
    // The import state lives in files of the profile, not in the shell core.
    let plan = match plan {
        Plan::Ready(reply) => return Some(reply),
        Plan::Import(peek) => {
            let reply = import_v08::http_get(&config::get().profile_dir, peek);
            log_line(&format!("#{id} import peek={peek} -> {}", import_outcome(&reply)));
            return Some(Reply::import(reply));
        }
        Plan::ImportResult(body) => {
            let reply = import_v08::http_result(&config::get().profile_dir, &body);
            log_line(&format!("#{id} import result -> {}", import_outcome(&reply)));
            return Some(Reply::import(reply));
        }
        Plan::Vault { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_vault(browser_id, body, slot, callback, cancelled) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::Profiles { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_profiles(browser_id, body, slot, callback, cancelled) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::StartupSettings { browser_id, frame_id, request } => {
            let Some(callback) = callback else { return Some(Reply::startup_settings_unavailable()) };
            return if start_startup_settings(browser_id, frame_id, request, slot, callback, cancelled) {
                None
            } else {
                Some(Reply::startup_settings_unavailable())
            };
        }
        Plan::HistorySources { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::HistorySources, "방문 기록 가져오기 화면을 다시 열어 주세요.",
                "naru-history-sources", slot, callback, cancelled,
                move |_| naru_browser::installed_history::handle(&body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::BookmarkSources { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::BookmarkSources, "북마크 가져오기 화면을 다시 열어 주세요.",
                "naru-bookmark-sources", slot, callback, cancelled,
                move |_| naru_browser::installed_bookmarks::handle(&body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::BrowserImport { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::BrowserImport, "브라우저 가져오기 화면을 다시 열어 주세요.",
                "naru-browser-import", slot, callback, cancelled,
                move |_| {
                    let result = naru_browser::browser_import::handle_with_profile(
                        &config::get().profile_dir,
                        &body,
                    );
                    if let Ok(ref value) = result {
                        if value.get("applied").and_then(|v| v.as_bool()) == Some(true) {
                            crate::frame_dialogs::invalidate_site_permissions_cache();
                        }
                    }
                    result
                },
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::UsageReport { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::UsageReport, "사용량 화면을 다시 열어 주세요.",
                "naru-usage-report", slot, callback, cancelled,
                move |_| naru_browser::usage_report::report(&config::get().profile_dir, &body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::ActivitySettings { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::Activity, "상황 인식 화면을 다시 열어 주세요.",
                "naru-activity-settings", slot, callback, cancelled,
                move |_| activity_request(&body, false),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::ActivityWorker(body) => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if action_worker("naru-activity-worker", slot, callback, cancelled, move || {
                activity_request(&body, true)
            }) { None } else { Some(Reply::unavailable()) };
        }
        Plan::ActivityDigest { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::Activity,
                "상황 인식 화면을 다시 열어 주세요.",
                "naru-activity-digest",
                slot,
                callback,
                cancelled,
                move |_| activity_digest_request(&body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::AutoSync(body) => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if action_worker("naru-auto-sync", slot, callback, cancelled, move || {
                naru_browser::device_service::auto_sync(&config::get().profile_dir, &body)
            }) { None } else { Some(Reply::unavailable()) };
        }
        Plan::SavedSync { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::CloudSync, "동기화 화면을 다시 열어 주세요.",
                "naru-saved-sync", slot, callback, cancelled,
                move |_| naru_browser::device_service::saved_sync(&config::get().profile_dir, &body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::BookmarkOutbox { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::CloudSync, "북마크 동기화 화면을 다시 열어 주세요.",
                "naru-bookmark-outbox", slot, callback, cancelled,
                move |_| naru_browser::bookmark_outbox::handle(&config::get().profile_dir, &body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::DurableDownloads { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::DurableDownloads, "다운로드 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-background-download", slot, callback, cancelled, move |owner| {
                    naru_browser::durable_download::store::handle(&config::get().profile_dir, owner, &body)
                },
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::DefaultApps { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_default_apps(browser_id, body, slot, callback, cancelled) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::UpdateCheck { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return start_update_check(browser_id, body, slot, callback, cancelled);
        }
        Plan::Diagnostics { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return start_diagnostics(browser_id, body, slot, callback, cancelled);
        }
        Plan::Channels { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-channels",
                slot,
                callback,
                cancelled,
                move |_owner| handle_channels_host_request(&config::get().profile_dir, &body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::Extensions { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_reply_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-extensions",
                slot,
                callback,
                cancelled,
                move |_owner| handle_extensions_host_request(&config::get().profile_dir, &body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::MediaPrefs { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-media-prefs",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    naru_browser::media_compat::handle_request(&config::get().profile_dir, &body)
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::TabSleep { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-tab-sleep",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    naru_browser::tab_sleep::handle_request(&config::get().profile_dir, &body)
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::MemoryStats { browser_id, method_get, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            const MEMORY_PAGES: &[RestrictedPage] =
                &[RestrictedPage::FrameChrome, RestrictedPage::Settings];
            return if start_reply_on_pages(
                browser_id,
                MEMORY_PAGES,
                "메모리 상태를 조회할 수 있는 나루 화면이 아닙니다.",
                "naru-memory-stats",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    if crate::frame::is_private_browser(browser_id) {
                        return Reply::refused(
                            403,
                            "Forbidden",
                            "비공개 창에서는 일반 프로필의 메모리 절전 설정에 접근할 수 없습니다.",
                        );
                    }
                    if !method_get {
                        if let Err(err) = naru_browser::tab_sleep::handle_request(
                            &config::get().profile_dir,
                            &body,
                        ) {
                            return Reply::local_action(Err(err));
                        }
                        crate::frame::notify_revision_bump();
                    }
                    Reply::local_action(Ok(crate::frame::memory_stats_snapshot(browser_id)))
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::Adblock { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-adblock",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    let trigger_sync = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .is_some_and(|v| {
                            let act = v.get("action").and_then(|a| a.as_str());
                            act == Some("add_subscription")
                                || (act == Some("set_subscription_enabled")
                                    && v.get("enabled").and_then(|e| e.as_bool()) == Some(true))
                        });
                    let profile_dir = config::get().profile_dir.clone();
                    let res = naru_browser::adblock::handle_request(&profile_dir, &body);
                    if res.is_ok() {
                        crate::frame::notify_revision_bump();
                        if trigger_sync && crate::app::adblock_auto_refresh_allowed() {
                            naru_browser::adblock::maybe_refresh_stale_subscriptions_async(
                                profile_dir,
                            );
                        }
                    }
                    res
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::OpenMiniPopup => {
            let Some(callback) = callback.cloned() else { return Some(Reply::unavailable()) };
            let (slot, cancelled) = (slot.clone(), cancelled.clone());
            return if crate::ui_thread::post(move || {
                if !cancelled.load(Ordering::Acquire) {
                    let ok = crate::frame::open_mini_popup_window();
                    finish_action(&slot, &callback, &cancelled, Reply::new(200, "OK", serde_json::json!({"ok":ok}).to_string()));
                }
            }) { None } else { Some(Reply::unavailable()) };
        }
        Plan::SettingsControl { browser_id, frame_id, request } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if settings_routes::start(browser_id, frame_id, request, slot, callback, cancelled) {
                None
            } else { Some(Reply::unavailable()) };
        }
        Plan::BrowserSettings { browser_id, method_get, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_reply_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-browser-settings",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    handle_browser_settings_host_request(
                        &config::get().profile_dir,
                        method_get,
                        &body,
                    )
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::WorkspaceSessions { browser_id, method_get, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_reply_on_page(
                browser_id,
                RestrictedPage::FrameChrome,
                "나루 프레임 창을 찾을 수 없습니다.",
                "naru-workspace-sessions",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    handle_workspace_sessions_host_request(
                        &config::get().profile_dir,
                        browser_id,
                        method_get,
                        &body,
                    )
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::ReaderMode { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            const READER_PAGES: &[RestrictedPage] =
                &[RestrictedPage::FrameChrome, RestrictedPage::Reader];
            return if start_reply_on_pages(
                browser_id,
                READER_PAGES,
                "리더 모드를 사용할 수 있는 나루 화면이 아닙니다.",
                "naru-reader-mode",
                slot,
                callback,
                cancelled,
                move |_owner| handle_reader_mode_host_request(browser_id, &body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::ResearchCompare { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            const COMPARE_PAGES: &[RestrictedPage] = &[
                RestrictedPage::Conversation,
                RestrictedPage::SidePanel,
                RestrictedPage::MiniChat,
            ];
            return if start_reply_on_pages(
                browser_id,
                COMPARE_PAGES,
                "리서치 비교를 사용할 수 있는 대화 화면이 아닙니다.",
                "naru-research-compare",
                slot,
                callback,
                cancelled,
                move |_owner| handle_research_compare_host_request(browser_id, &body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::AudibleSync(body) => {
            return Some(handle_audible_sync_host_request(&body));
        }
        Plan::SelectionPrompt { browser_id, method_get, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            const SELECTION_PAGES: &[RestrictedPage] = &[
                RestrictedPage::Conversation,
                RestrictedPage::SidePanel,
                RestrictedPage::MiniChat,
            ];
            return if start_reply_on_pages(
                browser_id,
                SELECTION_PAGES,
                "선택 텍스트 프롬프트를 사용할 수 있는 대화 화면이 아닙니다.",
                "naru-selection-prompt",
                slot,
                callback,
                cancelled,
                move |_owner| handle_selection_prompt_host_request(browser_id, method_get, &body),
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::FrameWait {
            browser_id,
            is_chrome,
            skip_vault,
            since,
            wait_ms,
        } => {
            let Some(callback) = callback else {
                return Some(Reply::unavailable());
            };
            let Some(waiter) = FrameWaiterSlot::acquire() else {
                let body = crate::frame::snapshot_for_caller(browser_id, is_chrome, || {
                    if skip_vault {
                        (false, true)
                    } else {
                        vault_lock_summary()
                    }
                })
                .to_string();
                return Some(Reply::new(200, "OK", body));
            };
            let answer = slot.clone();
            let cb = callback.clone();
            let cancel_flag = Arc::clone(cancelled);
            let spawned = std::thread::Builder::new()
                .name("naru-frame-wait".to_string())
                .spawn(move || {
                    let _waiter_guard = waiter;
                    let _ = crate::frame::wait_for_revision_change(
                        since,
                        Duration::from_millis(wait_ms),
                        &cancel_flag,
                    );
                    let reply = if cancel_flag.load(Ordering::Acquire) {
                        Reply::unavailable()
                    } else {
                        let body = crate::frame::snapshot_for_caller(browser_id, is_chrome, || {
                            if skip_vault {
                                (false, true)
                            } else {
                                vault_lock_summary()
                            }
                        })
                        .to_string();
                        Reply::new(200, "OK", body)
                    };
                    let _ = answer.set(reply);
                    cb.cont();
                });
            return match spawned {
                Ok(_) => None,
                Err(_) => Some(Reply::unavailable()),
            };
        }
        Plan::Shortcuts { browser_id, method_get, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_reply_on_page(
                browser_id,
                RestrictedPage::Settings,
                "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-shortcuts",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    handle_shortcuts_host_request(
                        &config::get().profile_dir,
                        Some(browser_id),
                        method_get,
                        &body,
                    )
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::PaymentPolicy { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if host_payment_policy::start_payment_policy(
                browser_id, body, slot, callback, cancelled,
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::PageTranslate { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if host_page_translate::start_page_translate(
                browser_id, body, slot, callback, cancelled,
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::AddArtifact { browser_id, conversation, path, name, body } => {
            let (Some(shell), Some(callback)) = (shell(), callback) else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::Conversation, "대화 파일 화면을 다시 열어 주세요.",
                "naru-artifact-add", slot, callback, cancelled,
                move |_| shell.add_session_artifact_bytes(conversation, path, name, body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::ProjectDocumentPreview { browser_id, name, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            // `start_on_page` refuses a private tab and any page but settings,
            // then parses on its own worker thread (not a CEF thread).
            return if start_on_page(
                browser_id, RestrictedPage::Settings, "설정 화면을 연 나루 창을 찾을 수 없습니다.",
                "naru-project-document", slot, callback, cancelled,
                move |_| project_document_text(&name, body),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::ConversationShare { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id, RestrictedPage::ConversationShare, "공유 관리 화면을 다시 열어 주세요.",
                "naru-share", slot, callback, cancelled,
                move |_| naru_browser::device_service::request(&body, "conversation-share"),
            ) { None } else { Some(Reply::unavailable()) };
        }
        Plan::Device { surface, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if action_worker("naru-device", slot, callback, cancelled, move || {
                naru_browser::device_service::request(&body, surface)
            }) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        Plan::RemoteExecutor { browser_id, body } => {
            let Some(callback) = callback else { return Some(Reply::unavailable()) };
            return if start_on_page(
                browser_id,
                RestrictedPage::RemoteTasks,
                "기기 간 작업 화면을 다시 열어 주세요.",
                "naru-remote-executor",
                slot,
                callback,
                cancelled,
                move |_owner| {
                    naru_browser::device_service::remote_host::handle_request(
                        &config::get().profile_dir,
                        &body,
                    )
                },
            ) {
                None
            } else {
                Some(Reply::unavailable())
            };
        }
        plan => plan,
    };
    let (Some(shell), Some(callback)) = (shell(), callback.cloned()) else {
        return Some(Reply::unavailable());
    };
    match plan {
        Plan::Ready(reply) => Some(reply),
        Plan::Import(_)
        | Plan::ImportResult(_)
        | Plan::Vault { .. }
        | Plan::Profiles { .. }
        | Plan::StartupSettings { .. }
        | Plan::DefaultApps { .. }
        | Plan::UpdateCheck { .. }
        | Plan::Diagnostics { .. }
        | Plan::Channels { .. }
        | Plan::Extensions { .. }
        | Plan::MediaPrefs { .. }
        | Plan::TabSleep { .. }
        | Plan::MemoryStats { .. }
        | Plan::Adblock { .. }
        | Plan::BrowserSettings { .. }
        | Plan::SettingsControl { .. }
        | Plan::OpenMiniPopup
        | Plan::WorkspaceSessions { .. }
        | Plan::ReaderMode { .. }
        | Plan::ResearchCompare { .. }
        | Plan::AudibleSync(_)
        | Plan::SelectionPrompt { .. }
        | Plan::FrameWait { .. }
        | Plan::Shortcuts { .. }
        | Plan::PaymentPolicy { .. }
        | Plan::PageTranslate { .. }
        | Plan::ProjectDocumentPreview { .. }
        | Plan::AddArtifact { .. }
        | Plan::BookmarkSources { .. }
        | Plan::HistorySources { .. }
        | Plan::BrowserImport { .. }
        | Plan::UsageReport { .. }
        | Plan::BookmarkOutbox { .. }
        | Plan::SavedSync { .. }
        | Plan::AutoSync(_)
        | Plan::ActivitySettings { .. }
        | Plan::ActivityWorker(_)
        | Plan::ActivityDigest { .. }
        | Plan::DurableDownloads { .. }
        | Plan::ConversationShare { .. }
        | Plan::Device { .. }
        | Plan::RemoteExecutor { .. } => {
            Some(Reply::unavailable())
        }
        Plan::CheckedRegionCommand {
            browser_id,
            target_id,
            body,
        } => {
            let answer = slot.clone();
            let cb = callback.clone();
            let ui_shell = shell.clone();
            let ui_cancel = Arc::clone(cancelled);
            let posted = crate::ui_thread::post(move || {
                if ui_cancel.load(Ordering::Acquire) {
                    let _ = answer.set(Reply::unavailable());
                    cb.cont();
                    return;
                }
                let mut sensitive = false;
                if let Some(bid) = browser_id {
                    if let Some(caller) =
                        crate::tabs::browser(bid).or_else(|| crate::frame::chrome_browser(bid))
                    {
                        let hwnd = crate::tabs::window_of(&caller);
                        if crate::tabs::is_off_the_record(&caller)
                            || (hwnd != 0 && crate::tabs::has_vault_page_in_window(hwnd))
                            || naru_browser::ai::claude_image::is_window_capture_protected(hwnd)
                        {
                            sensitive = true;
                        }
                    } else {
                        sensitive = true;
                    }
                } else {
                    sensitive = true;
                }
                if !sensitive {
                    if let Some(ref tid) = target_id {
                        let trimmed = tid.trim();
                        if trimmed.is_empty() {
                            sensitive = true;
                        } else if let Some((tab_id, target_browser)) =
                            crate::rt_engine::browser_of_target(trimmed)
                        {
                            let target_hwnd = crate::tabs::window_of(&target_browser);
                            let target_url = target_browser
                                .main_frame()
                                .map(|f| CefString::from(&f.url()).to_string())
                                .unwrap_or_default();
                            if crate::tabs::is_known_off_the_record(tab_id)
                                || crate::tabs::is_off_the_record(&target_browser)
                                || !naru_browser::ai::claude_image::is_allowed_external_image_source_url(&target_url)
                                || (target_hwnd != 0 && crate::tabs::has_vault_page_in_window(target_hwnd))
                                || naru_browser::ai::claude_image::is_window_capture_protected(target_hwnd)
                            {
                                sensitive = true;
                            }
                        } else if let Ok(numeric_id) = trimmed.parse::<i32>() {
                            if crate::tabs::is_known_off_the_record(numeric_id) {
                                sensitive = true;
                            } else if let Some(target_browser) = crate::tabs::browser(numeric_id) {
                                let target_hwnd = crate::tabs::window_of(&target_browser);
                                if crate::tabs::is_off_the_record(&target_browser)
                                    || (target_hwnd != 0
                                        && crate::tabs::has_vault_page_in_window(target_hwnd))
                                    || naru_browser::ai::claude_image::is_window_capture_protected(
                                        target_hwnd,
                                    )
                                {
                                    sensitive = true;
                                }
                            } else {
                                sensitive = true;
                            }
                        }
                    }
                }
                if !sensitive {
                    let focused = crate::tabs::focus();
                    if focused.tab != 0 {
                        if crate::tabs::is_known_off_the_record(focused.tab) {
                            sensitive = true;
                        } else if let Some(active) = crate::tabs::browser(focused.tab) {
                            let active_hwnd = crate::tabs::window_of(&active);
                            if crate::tabs::is_off_the_record(&active)
                                || (active_hwnd != 0
                                    && crate::tabs::has_vault_page_in_window(active_hwnd))
                                || naru_browser::ai::claude_image::is_window_capture_protected(
                                    active_hwnd,
                                )
                            {
                                sensitive = true;
                            }
                        }
                    }
                }
                if sensitive {
                    let _ = answer.set(Reply::refused(403, "Forbidden", SENSITIVE_IMAGE_BLOCKED));
                    cb.cont();
                    return;
                }
                let opener = std::thread::current().id();
                let inline = Arc::new(Mutex::new(None));
                let (cmd_answer, early) = (answer.clone(), inline.clone());
                let cmd_cb = cb.clone();
                ui_shell.command_with_outcome(&body, move |result| {
                    let reply = Reply::command(result);
                    if std::thread::current().id() == opener {
                        *early.lock().unwrap_or_else(|error| error.into_inner()) = Some(reply);
                    } else {
                        let _ = cmd_answer.set(reply);
                        cmd_cb.cont();
                    }
                });
                let early_reply = inline
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Some(reply) = early_reply {
                    let _ = answer.set(reply);
                    cb.cont();
                }
            });
            if posted { None } else { Some(Reply::unavailable()) }
        }
        Plan::Command(body) => {
            // A malformed command is answered on this thread, before
            // `command_with_outcome` returns: that request is simply handled now.
            let opener = std::thread::current().id();
            let inline = Arc::new(Mutex::new(None));
            let (answer, early) = (slot.clone(), inline.clone());
            shell.command_with_outcome(&body, move |result| {
                let reply = Reply::command(result);
                if std::thread::current().id() == opener {
                    *early.lock().unwrap_or_else(|error| error.into_inner()) = Some(reply);
                } else {
                    let _ = answer.set(reply);
                    callback.cont();
                }
            });
            let reply = inline.lock().unwrap_or_else(|error| error.into_inner()).take();
            reply
        }
        Plan::AttachFile {
            name,
            content_type,
            pasted,
            browser_id,
            provenance,
            body,
        } => {
            fn is_image_upload(content_type: &str, body: &[u8]) -> bool {
                let norm = content_type
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if norm.starts_with("image/") {
                    return true;
                }
                if naru_browser::file_attach::image_info(body).is_some()
                    || naru_browser::ai::claude_image::detect_allowed_format(body).is_ok()
                {
                    return true;
                }
                let head_len = body.len().min(256);
                let head = String::from_utf8_lossy(&body[..head_len])
                    .trim_start()
                    .to_ascii_lowercase();
                head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg"))
            }

            #[allow(clippy::too_many_arguments)]
            fn dispatch_attach_file(
                id: u64,
                shell: &ShellHandle,
                name: &str,
                content_type: &str,
                pasted: bool,
                verified_provenance: Option<naru_browser::ai::claude_image::ImageProvenance>,
                body: Vec<u8>,
                slot: &SharedReply,
                callback: Callback,
            ) -> Option<Reply> {
                let opener = std::thread::current().id();
                let inline = Arc::new(Mutex::new(None));
                let (answer, early) = (slot.clone(), inline.clone());
                shell.attach_file_with_provenance(
                    name,
                    content_type,
                    pasted,
                    verified_provenance,
                    body,
                    move |result| {
                        log_line(&format!(
                            "#{id} attach-file -> {}",
                            if result.is_ok() { "attached" } else { "refused" }
                        ));
                        let reply = Reply::command(result);
                        if std::thread::current().id() == opener {
                            *early.lock().unwrap_or_else(|error| error.into_inner()) = Some(reply);
                        } else {
                            let _ = answer.set(reply);
                            callback.cont();
                        }
                    },
                );
                let taken = inline
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                taken
            }

            let check_provenance_on_ui = is_image_upload(&content_type, &body)
                || provenance.source_tab_id.is_some()
                || provenance.upload_origin.as_deref() == Some("paste");
            if !check_provenance_on_ui {
                return dispatch_attach_file(
                    id,
                    &shell,
                    &name,
                    &content_type,
                    pasted,
                    None,
                    body,
                    slot,
                    callback,
                );
            }

            let body_slot = Arc::new(Mutex::new(Some(body)));
            let ui_body = Arc::clone(&body_slot);
            let answer = slot.clone();
            let cb = callback.clone();
            let ui_shell = shell.clone();
            let ui_cancel = Arc::clone(cancelled);
            let posted = crate::ui_thread::post(move || {
                let Some(mut payload) = ui_body
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take()
                else {
                    return;
                };
                if ui_cancel.load(Ordering::Acquire) {
                    naru_browser::ai::claude_image::scrub_vec(&mut payload);
                    let _ = answer.set(Reply::unavailable());
                    cb.cont();
                    return;
                }
                let mut sensitive = false;
                if let Some(bid) = browser_id {
                    if let Some(caller) =
                        crate::tabs::browser(bid).or_else(|| crate::frame::chrome_browser(bid))
                    {
                        let caller_url = caller
                            .main_frame()
                            .map(|f| CefString::from(&f.url()).to_string())
                            .unwrap_or_default();
                        let allowed_surface = matches!(
                            restricted_page(&caller_url, true),
                            Some(
                                RestrictedPage::Conversation
                                    | RestrictedPage::SidePanel
                                    | RestrictedPage::MiniChat
                            )
                        );
                        let caller_hwnd = crate::tabs::window_of(&caller);
                        if crate::tabs::is_off_the_record(&caller)
                            || !allowed_surface
                            || naru_browser::ai::claude_image::is_window_capture_protected(
                                caller_hwnd,
                            )
                        {
                            sensitive = true;
                        }
                    } else {
                        sensitive = true;
                    }
                } else {
                    sensitive = true;
                }

                if !sensitive {
                    if let Some(tid) = provenance.source_tab_id {
                        if crate::tabs::is_known_off_the_record(tid) {
                            sensitive = true;
                        } else if let Some(src) = crate::tabs::browser(tid) {
                            let src_url = src
                                .main_frame()
                                .map(|f| CefString::from(&f.url()).to_string())
                                .unwrap_or_default();
                            let src_hwnd = crate::tabs::window_of(&src);
                            if crate::tabs::is_off_the_record(&src)
                                || !naru_browser::ai::claude_image::is_allowed_external_image_source_url(
                                    &src_url,
                                )
                                || naru_browser::ai::claude_image::is_window_capture_protected(
                                    src_hwnd,
                                )
                            {
                                sensitive = true;
                            }
                        } else {
                            sensitive = true;
                        }
                    }
                }

                if !sensitive && provenance.upload_origin.as_deref() == Some("paste") {
                    if crate::tabs::is_current_clipboard_tainted() {
                        sensitive = true;
                    } else {
                        let focused = crate::tabs::focus();
                        if focused.tab != 0 && crate::tabs::is_known_off_the_record(focused.tab) {
                            sensitive = true;
                        } else if let Some(active) = crate::tabs::browser(focused.tab) {
                            let active_hwnd = crate::tabs::window_of(&active);
                            if crate::tabs::is_off_the_record(&active)
                                || (active_hwnd != 0
                                    && crate::tabs::has_vault_page_in_window(active_hwnd))
                                || (active_hwnd != 0
                                    && naru_browser::ai::claude_image::is_window_capture_protected(
                                        active_hwnd,
                                    ))
                            {
                                sensitive = true;
                            }
                        }
                        if !sensitive {
                            let clip = naru_browser::ai::claude_image::clipboard_owner_hwnd();
                            if clip != 0
                                && naru_browser::ai::claude_image::hwnd_belongs_to_current_process(
                                    clip,
                                )
                            {
                                let root_hwnd = crate::tabs::root_window_handle(clip);
                                let target = if root_hwnd != 0 { root_hwnd } else { clip };
                                if crate::tabs::is_known_off_the_record_window(target)
                                    || crate::tabs::has_vault_page_in_window(target)
                                    || (naru_browser::ai::claude_image::is_visible_window(target)
                                        && naru_browser::ai::claude_image::is_window_capture_protected(
                                            target,
                                        ))
                                    || (naru_browser::ai::claude_image::is_visible_window(clip)
                                        && naru_browser::ai::claude_image::is_window_capture_protected(
                                            clip,
                                        ))
                                {
                                    sensitive = true;
                                }
                            }
                        }
                    }
                }

                if sensitive {
                    naru_browser::ai::claude_image::scrub_vec(&mut payload);
                    let _ = answer.set(Reply::refused(403, "Forbidden", SENSITIVE_IMAGE_BLOCKED));
                    cb.cont();
                    return;
                }

                let verified_provenance = Some(naru_browser::ai::claude_image::ImageProvenance {
                    is_off_the_record: false,
                    vault_tainted: false,
                    wda_protected: false,
                    source_origin: provenance.source_url.clone(),
                });

                if let Some(reply) = dispatch_attach_file(
                    id,
                    &ui_shell,
                    &name,
                    &content_type,
                    pasted,
                    verified_provenance,
                    payload,
                    &answer,
                    cb.clone(),
                ) {
                    let _ = answer.set(reply);
                    cb.cont();
                }
            });
            if posted {
                None
            } else {
                if let Some(mut leftover) = body_slot
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take()
                {
                    naru_browser::ai::claude_image::scrub_vec(&mut leftover);
                }
                Some(Reply::unavailable())
            }
        }
        Plan::SessionFile { conversation, path, format } => {
            // The file is read (and document text extracted) on
            // a thread of its own: neither a CEF thread nor the shell core
            // waits for the disk or the parser.
            let answer = slot.clone();
            let spawned = std::thread::Builder::new()
                .name("naru-session-file".into())
                .spawn(move || {
                    let reply = match format {
                        SessionFormat::PdfText => Reply::pdf_preview(shell.session_pdf_preview(&conversation, &path)),
                        SessionFormat::TextPreview => Reply::session_file(shell.session_text_preview(&conversation, &path)),
                        SessionFormat::DocumentText => Reply::document_preview(shell.session_document_preview(&conversation, &path)),
                        SessionFormat::Original => Reply::session_file(shell.session_file(&conversation, &path)),
                    };
                    // Only how it went: neither the name nor the content.
                    log_line(&format!(
                        "#{id} session-file -> {} ({} bytes)",
                        reply.status,
                        reply.file.as_ref().map_or(0, |file| file.bytes.len())
                    ));
                    let _ = answer.set(reply);
                    callback.cont();
                });
            match spawned {
                Ok(_) => None,
                Err(_) => Some(Reply::unavailable()),
            }
        }
        Plan::State(since) => {
            // `since=0` is answered on the shell core's next turn: it never
            // waits, so it does not take one of the waiting places.
            let mut waiter = None;
            if since != 0 {
                waiter = WaiterSlot::acquire(id);
                if waiter.is_none() {
                    log_wait(&format!("#{id} state wait refused: {MAX_STATE_WAITERS} already held"));
                    return Some(Reply::error(429, "Too Many Requests", "too_many_waiters"));
                }
            }
            let answer = slot.clone();
            let wait_id = shell.wait_state_with(since, STATE_WAIT, move |snapshot| {
                if let Some(waiter) = waiter.as_mut() {
                    waiter.answered = Some(snapshot.revision);
                }
                let _ = answer.set(Reply::state(snapshot));
                drop(waiter);
                callback.cont();
            });
            match wait_id {
                Some(wait_id) => {
                    *held.lock().unwrap_or_else(|error| error.into_inner()) =
                        Some(HeldWait { shell, wait_id });
                    None
                }
                None => Some(Reply::unavailable()),
            }
        }
    }
}

wrap_resource_handler! {
    struct ApiResponse {
        id: u64,
        plan: Arc<Mutex<Option<Plan>>>,
        reply: SharedReply,
        offset: Arc<AtomicUsize>,
        held: Arc<Mutex<Option<HeldWait>>>,
        cancelled: Arc<AtomicBool>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut i32>,
            callback: Option<&mut Callback>,
        ) -> i32 {
            let plan = self
                .plan
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
                .unwrap_or_else(|| Plan::Ready(Reply::error(500, "Internal Server Error", "opened_twice")));
            let now = match start(self.id, plan, &self.reply, &self.held, &self.cancelled, callback) {
                Some(reply) => {
                    let _ = self.reply.set(reply);
                    1
                }
                // Answered later: the shell core continues the callback.
                None => 0,
            };
            if let Some(handle_request) = handle_request {
                *handle_request = now;
            }
            1
        }

        fn cancel(&self) {
            self.cancelled.store(true, Ordering::Release);
            crate::frame::wake_revision_waiters();
            // The page went away (or the fetch was aborted) while the request
            // was held: take it out of the shell core's waiting list.
            let held = self.held.lock().unwrap_or_else(|error| error.into_inner()).take();
            if held.is_some() && self.reply.get().is_none() {
                log_wait(&format!("#{} state wait cancelled by the client", self.id));
            }
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            let Some(response) = response else {
                return;
            };
            let missing = Reply::error(500, "Internal Server Error", "no_reply");
            let reply = self.reply.get().unwrap_or(&missing);
            response.set_status(reply.status);
            response.set_status_text(Some(&CefString::from(reply.status_text)));
            match &reply.file {
                Some(file) => response.set_mime_type(Some(&CefString::from(file.mime))),
                None => {
                    response.set_mime_type(Some(&CefString::from("application/json")));
                    response.set_charset(Some(&CefString::from("utf-8")));
                }
            }
            let set = |name: &str, value: &str| {
                response.set_header_by_name(
                    Some(&CefString::from(name)),
                    Some(&CefString::from(value)),
                    1,
                );
            };
            set("Cache-Control", "no-store");
            set("X-Content-Type-Options", "nosniff");
            if let Some(name) = reply.file.as_ref().and_then(|file| file.download.as_deref()) {
                // RFC 6266 with the name percent-encoded (RFC 5987).
                let encoded: String = name
                    .bytes()
                    .map(|byte| match byte {
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => {
                            char::from(byte).to_string()
                        }
                        _ => format!("%{byte:02X}"),
                    })
                    .collect();
                set(
                    "Content-Disposition",
                    &format!("attachment; filename*=UTF-8''{encoded}"),
                );
            }
            if reply.allow_origin {
                set("Access-Control-Allow-Origin", &config::shell_origin());
                set("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
                set("Access-Control-Allow-Headers", "content-type, x-naru-file-name, x-naru-pasted-text, x-naru-conversation-id, x-naru-artifact-path, x-naru-source-url, x-naru-source-vault, x-naru-source-tab-id, x-naru-upload-origin");
                set("Vary", "Origin");
            }
            if let Some(response_length) = response_length {
                *response_length = if self.reply.get().is_some() {
                    reply.bytes().len() as i64
                } else {
                    0
                };
            }
        }

        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn read(
            &self,
            data_out: *mut u8,
            bytes_to_read: i32,
            bytes_read: Option<&mut i32>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> i32 {
            let Some(bytes_read) = bytes_read else {
                return 0;
            };
            let body = self.reply.get().map(Reply::bytes).unwrap_or_default();
            let offset = self.offset.load(Ordering::SeqCst);
            let remaining = body.len().saturating_sub(offset);
            let count = remaining.min(bytes_to_read.max(0) as usize);
            if count == 0 {
                *bytes_read = 0;
                return 0;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(body.as_ptr().add(offset), data_out, count);
            }
            self.offset.store(offset + count, Ordering::SeqCst);
            *bytes_read = count as i32;
            1
        }
    }
}

#[cfg(test)]
mod restricted_api_tests {
    use super::*;

    fn request(origin: &str, path: &str, page: Option<RestrictedPage>, body: &str) -> Plan {
        route(
            "POST",
            path,
            "",
            RequestContext { without_frame: false, initiator: origin, page, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            Ok(body.as_bytes().to_vec()),
            None,
        )
    }

    #[test]
    fn share_management_requires_its_top_level_extension_page() {
        let origin = config::shell_origin();
        let url = format!("{origin}/conversation-share.html#draft");
        let page = restricted_page(&url, true);
        assert!(page == Some(RestrictedPage::ConversationShare));
        assert!(matches!(request(&origin, DEVICE_PATH, page, "{}"), Plan::ConversationShare { .. }));
        assert!(restricted_page(&url, false).is_none());
        assert!(restricted_page("https://example.test/conversation-share.html", true).is_none());
        assert!(restricted_page(&format!("{origin}/conversation-share.html.extra"), true).is_none());
    }

    #[test]
    fn restricted_routes_require_the_exact_top_level_builtin_page() {
        let origin = config::shell_origin();
        let vault = format!("{origin}/vault.html");
        assert!(restricted_page(&vault, false).is_none());
        assert!(restricted_page(&format!("{vault}?ignored"), true).is_none());
        assert!(restricted_page("https://example.test/vault.html", true).is_none());
        let page = restricted_page(&vault, true);
        assert!(matches!(
            request(&origin, VAULT_PATH, page, r#"{"action":"list"}"#),
            Plan::Vault { browser_id: 1, .. }
        ));
        for plan in [
            request(&origin, VAULT_PATH, None, "{}"),
            request(&origin, VAULT_PATH, Some(RestrictedPage::Terminal), "{}"),
            request("https://example.test", VAULT_PATH, page, "{}"),
            request(&origin, DEVICE_PATH, page, "{}"),
        ] {
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(
            request(&origin, DEVICE_PATH, Some(RestrictedPage::CloudSync), "{}"),
            Plan::Device { surface: "cloud-sync", .. }
        ));
        assert!(matches!(
            request(&origin, DEVICE_PATH, Some(RestrictedPage::RemoteTasks), "{}"),
            Plan::Device { surface: "remote-tasks", .. }
        ));
    }

    #[test]
    fn auto_sync_requires_a_frameless_request_from_the_builtin_extension() {
        let origin = config::shell_origin();
        let command = br#"{"type":"naru_auto_sync","operation":"list"}"#;
        let plan = |initiator, without_frame, browser_id| route(
            "POST", AUTO_SYNC_PATH, "",
            RequestContext { initiator, without_frame, page: None, browser_id, document_frame_id: None, is_off_the_record: false },
            Ok(command.to_vec()), None,
        );
        assert!(matches!(plan(&origin, true, None), Plan::AutoSync(_)));
        for denied in [
            plan(&origin, false, None), plan(&origin, true, Some(1)),
            plan("https://example.test", true, None),
            request(&origin, AUTO_SYNC_PATH, Some(RestrictedPage::CloudSync), "{}"),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }
    }

    #[test]
    fn activity_settings_and_observations_require_their_respective_callers() {
        let origin = config::shell_origin();
        let page = restricted_page(&format!("{origin}/context-activity.html"), true);
        assert!(matches!(request(&origin, ACTIVITY_SETTINGS, page, "{}"), Plan::ActivitySettings { .. }));
        let worker = |path, source| route(
            "POST", path, "",
            RequestContext { initiator: source, without_frame: true, page: None, browser_id: None, document_frame_id: None, is_off_the_record: false },
            Ok(br#"{"op":"policy"}"#.to_vec()), None,
        );
        assert!(matches!(worker(ACTIVITY_WORKER, &origin), Plan::ActivityWorker(_)));
        for denied in [
            worker(ACTIVITY_SETTINGS, &origin), worker(ACTIVITY_WORKER, "https://example.test"),
            request(&origin, ACTIVITY_WORKER, page, "{}"),
            request(&origin, ACTIVITY_SETTINGS, Some(RestrictedPage::Settings), "{}"),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(
            restricted_page(&format!("{origin}/cloud-sync.html#sync-memories"), true),
            Some(RestrictedPage::CloudSync)
        ));
    }

    #[test]
    fn saved_sync_is_only_available_to_the_sync_page_in_a_browser_tab() {
        let origin = config::shell_origin();
        let cloud = restricted_page(&format!("{origin}/cloud-sync.html"), true);
        let body = r#"{"type":"naru_sync_credential","operation":"status"}"#;
        assert!(matches!(request(&origin, SAVED_SYNC_PATH, cloud, body), Plan::SavedSync { browser_id: 1, .. }));
        for denied in [
            request(&origin, SAVED_SYNC_PATH, Some(RestrictedPage::DeviceManagement), body),
            request(&origin, SAVED_SYNC_PATH, None, body),
            request("https://example.test", SAVED_SYNC_PATH, cloud, body),
            request(&origin, "/v1/command", cloud, body),
            route(
                "POST", SAVED_SYNC_PATH, "",
                RequestContext { without_frame: false, initiator: &origin, page: cloud, browser_id: None, document_frame_id: None, is_off_the_record: false },
                Ok(body.as_bytes().to_vec()), None,
            ),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }
    }

    #[test]
    fn device_management_route_requires_its_exact_top_level_page() {
        let origin = config::shell_origin();
        let url = format!("{origin}/device-management.html");
        let page = restricted_page(&url, true);
        assert!(page == Some(RestrictedPage::DeviceManagement));
        assert!(matches!(
            request(&origin, DEVICE_PATH, page, "{}"),
            Plan::Device { surface: "device-management", .. }
        ));
        assert!(restricted_page(&url, false).is_none());
        assert!(restricted_page(&format!("{url}?x"), true).is_none());
        assert!(restricted_page(&format!("{url}#x"), true).is_none());
        assert!(restricted_page(&format!("{url}.extra"), true).is_none());
        assert!(restricted_page("https://example.test/device-management.html", true).is_none());
        // Other restricted pages and foreign origins never reach this surface, and it reaches no other route.
        for plan in [
            request(&origin, DEVICE_PATH, None, "{}"),
            request(&origin, DEVICE_PATH, Some(RestrictedPage::Settings), "{}"),
            request(&origin, DEVICE_PATH, Some(RestrictedPage::Vault), "{}"),
            request("https://example.test", DEVICE_PATH, page, "{}"),
            request(&origin, VAULT_PATH, page, "{}"),
            request(&origin, PROFILES_PATH, page, "{}"),
            request(&origin, TERMINAL_PATH, page, "{}"),
        ] {
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }
        let with_query = route(
            "POST",
            DEVICE_PATH,
            "x=1",
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            Ok(b"{}".to_vec()),
            None,
        );
        assert!(matches!(with_query, Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn profile_route_requires_the_top_level_profile_page_of_a_tab() {
        let origin = config::shell_origin();
        let profiles = format!("{origin}/profiles.html");
        assert!(restricted_page(&profiles, false).is_none());
        assert!(restricted_page(&format!("{profiles}#x"), true).is_none());
        assert!(restricted_page("https://example.test/profiles.html", true).is_none());
        let page = restricted_page(&profiles, true);
        assert!(page == Some(RestrictedPage::Profiles));
        assert!(matches!(
            request(&origin, PROFILES_PATH, page, r#"{"action":"list"}"#),
            Plan::Profiles { browser_id: 1, .. }
        ));
        for plan in [
            request(&origin, PROFILES_PATH, None, "{}"),
            request(&origin, PROFILES_PATH, Some(RestrictedPage::Vault), "{}"),
            request(&origin, PROFILES_PATH, Some(RestrictedPage::Terminal), "{}"),
            request("https://example.test", PROFILES_PATH, page, "{}"),
            request("null", PROFILES_PATH, page, "{}"),
            request(&origin, VAULT_PATH, page, "{}"),
            request(&origin, TERMINAL_PATH, page, "{}"),
        ] {
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }
        // A service worker (no tab) cannot use it.
        let no_tab = route(
            "POST",
            PROFILES_PATH,
            "",
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: None, document_frame_id: None, is_off_the_record: false },
            Ok(b"{}".to_vec()),
            None,
        );
        assert!(matches!(no_tab, Plan::Ready(reply) if reply.status == 403));
        // A query string is refused as well.
        let query = route(
            "POST",
            PROFILES_PATH,
            "path=C:/",
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            Ok(b"{}".to_vec()),
            None,
        );
        assert!(matches!(query, Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn startup_settings_requires_the_exact_top_level_page_and_frame_identity() {
        let origin = config::shell_origin();
        let url = format!("{origin}/startup-settings.html");
        let page = restricted_page(&url, true);
        assert!(page == Some(RestrictedPage::StartupSettings));
        assert!(restricted_page(&url, false).is_none());
        for suffix in ["#", "#general", "?", "?general", "/extra"] {
            assert!(restricted_page(&format!("{url}{suffix}"), true).is_none());
        }
        assert!(restricted_page("https://example.test/startup-settings.html", true).is_none());

        let plan = |method: &str, query: &str, initiator: &str, page: Option<RestrictedPage>,
                    browser_id, document_frame_id: Option<&str>, body: &[u8]| {
            route(
                method, STARTUP_SETTINGS_PATH, query,
                RequestContext { initiator, without_frame: page.is_none(), page, browser_id, document_frame_id, is_off_the_record: false },
                Ok(body.to_vec()), None,
            )
        };
        let view = br#"{"op":"view"}"#;
        assert!(matches!(
            plan("POST", "", &origin, page, Some(1), Some("frame"), view),
            Plan::StartupSettings { browser_id: 1, frame_id, request: crate::startup::SettingsRequest::View }
                if frame_id == "frame"
        ));
        for blocked in [
            plan("POST", "op=view", &origin, page, Some(1), Some("frame"), view),
            plan("POST", "", &origin, page, Some(1), None, view),
            plan("POST", "", &origin, page, Some(1), Some(""), view),
            plan("POST", "", &origin, page, None, Some("frame"), view),
            plan("POST", "", &origin, None, None, None, view),
            plan("POST", "", &origin, Some(RestrictedPage::Settings), Some(1), Some("frame"), view),
        ] {
            assert!(matches!(blocked, Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(
            plan("POST", "", "https://example.test", page, Some(1), Some("frame"), view),
            Plan::Ready(reply) if reply.status == 403 && !reply.allow_origin
        ));
        assert!(matches!(
            plan("GET", "", &origin, page, Some(1), Some("frame"), view),
            Plan::Ready(reply) if reply.status == 405
        ));
        assert!(matches!(
            plan("POST", "", &origin, page, Some(1), Some("frame"), b"{}"),
            Plan::Ready(reply) if reply.status == 400
        ));
        assert!(matches!(request(&origin, STARTUP_PAGES_PATH, page, "{}"), Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn default_apps_route_requires_the_top_level_settings_page_of_a_tab() {
        let origin = config::shell_origin();
        let settings = format!("{origin}/settings.html");
        assert!(restricted_page(&settings, false).is_none());
        assert!(restricted_page(&format!("{settings}#general"), true) == Some(RestrictedPage::Settings));
        assert!(restricted_page(&format!("{settings}?view=compact#general"), true) == Some(RestrictedPage::Settings));
        assert!(restricted_page(&format!("{settings}/other#general"), true).is_none());
        assert!(restricted_page("https://example.test/settings.html", true).is_none());
        let page = restricted_page(&settings, true);
        assert!(page == Some(RestrictedPage::Settings));
        assert!(matches!(
            request(&origin, DEFAULT_APPS_PATH, page, r#"{"action":"open"}"#),
            Plan::DefaultApps { browser_id: 1, .. }
        ));
        for plan in [
            request(&origin, DEFAULT_APPS_PATH, None, "{}"),
            request(&origin, DEFAULT_APPS_PATH, Some(RestrictedPage::Profiles), "{}"),
            request(&origin, DEFAULT_APPS_PATH, Some(RestrictedPage::Vault), "{}"),
            request(&origin, DEFAULT_APPS_PATH, Some(RestrictedPage::Terminal), "{}"),
            request("https://example.test", DEFAULT_APPS_PATH, page, "{}"),
            request(&origin, PROFILES_PATH, page, "{}"),
            request(&origin, VAULT_PATH, page, "{}"),
            request(&origin, TERMINAL_PATH, page, "{}"),
        ] {
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }
        let no_tab = route(
            "POST",
            DEFAULT_APPS_PATH,
            "",
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: None, document_frame_id: None, is_off_the_record: false },
            Ok(b"{}".to_vec()),
            None,
        );
        assert!(matches!(no_tab, Plan::Ready(reply) if reply.status == 403));
        let query = route(
            "POST",
            DEFAULT_APPS_PATH,
            "uri=calc",
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            Ok(b"{}".to_vec()),
            None,
        );
        assert!(matches!(query, Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn profile_launch_passes_only_the_profile_and_extension_folders() {
        let args = profile_launch_args(
            std::path::Path::new(r"D:\naru home\profile-cef.profiles\p0123456789abcd"),
            std::path::Path::new(r"D:\naru home\app\naru\extension"),
        );
        assert_eq!(
            args,
            vec![
                std::ffi::OsString::from(r"--profile=D:\naru home\profile-cef.profiles\p0123456789abcd"),
                std::ffi::OsString::from(r"--naru-extension=D:\naru home\app\naru\extension"),
            ]
        );
    }

    #[test]
    fn browser_import_requires_the_exact_top_level_page_and_post() {
        let origin = config::shell_origin();
        let url = format!("{origin}/browser-import.html");
        let page = restricted_page(&url, true);
        let plan = |method: &str, query: &str, initiator: &str, page, browser_id| route(
            method, BROWSER_IMPORT_PATH, query,
            RequestContext { without_frame: false, initiator, page, browser_id, document_frame_id: None, is_off_the_record: false },
            Ok(br#"{"op":"list"}"#.to_vec()), None,
        );
        assert!(matches!(plan("POST", "", &origin, page, Some(7)),
            Plan::BrowserImport { browser_id: 7, .. }));
        for denied in [
            restricted_page(&url, false),
            restricted_page(&format!("{url}?preview=1"), true),
            restricted_page(&format!("{url}#preview"), true),
            Some(RestrictedPage::Settings),
            Some(RestrictedPage::HistorySources),
            Some(RestrictedPage::BookmarkSources),
        ] {
            assert!(matches!(plan("POST", "", &origin, denied, Some(7)),
                Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(plan("POST", "", &origin, page, None),
            Plan::Ready(reply) if reply.status == 403));
        assert!(matches!(plan("POST", "path=x", &origin, page, Some(7)),
            Plan::Ready(reply) if reply.status == 403));
        assert!(matches!(plan("POST", "", "https://example.test", page, Some(7)),
            Plan::Ready(reply) if reply.status == 403 && !reply.allow_origin));
        assert!(matches!(plan("GET", "", &origin, page, Some(7)),
            Plan::Ready(reply) if reply.status == 405));
    }

    #[test]
    fn artifact_upload_requires_the_conversation_page_and_decodes_names() {
        let origin = config::shell_origin();
        let id = "00000000-0000-0000-0000-000000000123";
        let plan = |page, query: &str, body| route(
            "POST", SESSION_ARTIFACT_PATH, query,
            RequestContext { without_frame: false, initiator: &origin, page, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            body, artifact_headers(id.into(), "artifacts%2Fbatch", "%ED%95%9C%20%23%25.bin"),
        );
        let url = format!("{origin}/conversation.html#files");
        let page = restricted_page(&url, true);
        assert!(matches!(plan(page, "", Ok(vec![0, 255])),
            Plan::AddArtifact { conversation, path, name, body, .. }
                if conversation == id && path == "artifacts/batch" && name == "한 #%.bin" && body == [0, 255]));
        for denied in [restricted_page(&url, false), Some(RestrictedPage::Settings)] {
            assert!(matches!(plan(denied, "", Ok(vec![])), Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(plan(page, "extra=1", Ok(vec![])), Plan::Ready(reply) if reply.status == 403));
        assert!(matches!(plan(page, "", Err(BodyFault::TooLarge)), Plan::Ready(reply) if reply.status == 413));
        assert!(artifact_headers(id.into(), "artifacts", "%ff").is_none());
    }

    #[test]
    fn the_session_file_route_accepts_known_formats() {
        let origin = config::shell_origin();
        let get = |query: &str| {
            route(
                "GET",
                SESSION_FILE_PATH,
                query,
                RequestContext { without_frame: false, initiator: &origin, page: None, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
                Ok(Vec::new()),
                None,
            )
        };
        assert!(matches!(
            get("conversation=c1&path=artifacts/a.pdf"),
            Plan::SessionFile { format: SessionFormat::Original, .. }
        ));
        assert!(matches!(get("conversation=c1&path=artifacts/a.md&format=text-preview"),
            Plan::SessionFile { format: SessionFormat::TextPreview, .. }));
        assert!(matches!(
            get("conversation=c1&path=artifacts/a.hwpx&format=document-text"),
            Plan::SessionFile { format: SessionFormat::DocumentText, ref path, .. } if path == "artifacts/a.hwpx"
        ));
        assert!(matches!(
            get("conversation=c1&path=artifacts/a.pdf&format=pdf-text"),
            Plan::SessionFile { format: SessionFormat::PdfText, ref path, .. } if path == "artifacts/a.pdf"
        ));
        for query in [
            "conversation=c1&path=artifacts/a.pdf&format=html",
            "conversation=c1&path=artifacts/a.pdf&format=",
            "conversation=c1&path=artifacts/a.pdf&format=%ZZ",
            "path=artifacts/a.pdf&format=pdf-text",
        ] {
            assert!(matches!(get(query), Plan::Ready(reply) if reply.status == 400), "{query}");
        }
        // Another origin gets nothing, format or not.
        let foreign = route(
            "GET",
            SESSION_FILE_PATH,
            "conversation=c1&path=artifacts/a.pdf&format=pdf-text",
            RequestContext { without_frame: false, initiator: "https://example.test", page: None, browser_id: Some(1), document_frame_id: None, is_off_the_record: false },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(foreign, Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn a_document_preview_answer_is_json_and_never_the_archive() {
        let reply = Reply::document_preview(Ok(DocumentPreview { text: "한글 본문".into(), cut: true }));
        assert!(reply.file.is_none());
        assert_eq!(reply.status, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply.body).unwrap(),
            serde_json::json!({"ok": true, "text": "한글 본문", "cut": true})
        );
        assert_eq!(Reply::document_preview(Err(DocumentPreviewError::NotFound)).status, 404);
        assert_eq!(Reply::document_preview(Err(DocumentPreviewError::TooLarge)).status, 413);
        assert_eq!(Reply::document_preview(Err(DocumentPreviewError::Busy)).status, 429);
        let invalid = Reply::document_preview(Err(DocumentPreviewError::Invalid));
        assert!(invalid.file.is_none());
        assert_eq!(invalid.body.as_ref(), r#"{"ok":false,"error":"document_invalid"}"#);
    }

    #[test]
    fn a_pdf_preview_answer_is_json_and_never_the_file() {
        let reply = Reply::pdf_preview(Err(PdfPreviewError::Corrupt));
        assert!(reply.file.is_none());
        assert_eq!((reply.status, &*reply.body), (200, r#"{"ok":false,"error":"pdf_corrupt"}"#));
        assert_eq!(Reply::pdf_preview(Err(PdfPreviewError::NotFound)).status, 404);
        assert_eq!(Reply::pdf_preview(Err(PdfPreviewError::Busy)).status, 429);
        let ok = Reply::pdf_preview(Ok(PdfPreview {
            text: "--- 1쪽 ---\n본문".into(),
            pages: 1,
            pages_read: 1,
            pages_failed: 0,
            no_text: false,
            cut: false,
        }));
        assert!(ok.file.is_none());
        let body: serde_json::Value = serde_json::from_str(&ok.body).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["text"], "--- 1쪽 ---\n본문");
    }

    #[test]
    fn terminal_command_can_only_use_its_dedicated_route() {
        let origin = config::shell_origin();
        let restricted = Some(RestrictedPage::Terminal);
        let terminal = r#"{"type":"terminal_open","project_id":"fixture"}"#;
        assert!(matches!(request(&origin, TERMINAL_PATH, restricted, terminal), Plan::Command(_)));
        for plan in [
            request(&origin, "/v1/command", restricted, terminal),
            request(&origin, TERMINAL_PATH, None, terminal),
            request(&origin, TERMINAL_PATH, restricted, r#"{"type":"ai_status"}"#),
        ] {
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }
        let duplicate = r#"{"type":"terminal_open","type":"ai_status"}"#;
        assert!(matches!(
            request(&origin, "/v1/command", restricted, duplicate),
            Plan::Command(body) if body == br#"{"type":"ai_status"}"#
        ));
        let duplicate = r#"{"type":"ai_status","type":"terminal_open"}"#;
        assert!(matches!(
            request(&origin, "/v1/command", restricted, duplicate),
            Plan::Ready(reply) if reply.status == 403
        ));
        assert!(matches!(
            request(&origin, "/v1/command", None, r#"{"type":"ai_status"}"#),
            Plan::Command(_)
        ));
    }

    #[test]
    fn off_the_record_requests_reject_restricted_routes() {
        let origin = config::shell_origin();
        let otr_context = RequestContext {
            initiator: &origin,
            without_frame: false,
            page: Some(RestrictedPage::Vault),
            browser_id: Some(1),
            document_frame_id: None,
            is_off_the_record: true,
        };
        for path in [
            "/v1/command",
            ATTACH_FILE_PATH,
            SESSION_ARTIFACT_PATH,
            SESSION_FILE_PATH,
            "/v1/state",
            VAULT_PATH,
            TERMINAL_PATH,
            PROFILES_PATH,
            SAVED_SYNC_PATH,
            AUTO_SYNC_PATH,
            ACTIVITY_SETTINGS,
            ACTIVITY_WORKER,
            ACTIVITY_DIGEST_PATH,
            CHANNELS_PATH,
            PAYMENT_POLICY_PATH,
            BOOKMARK_OUTBOX_PATH,
            DURABLE_DOWNLOADS_PATH,
            STARTUP_SETTINGS_PATH,
            BROWSER_IMPORT_PATH,
            DEFAULT_APPS_PATH,
            UPDATE_CHECK_PATH,
            DIAGNOSTICS_PATH,
            DEVICE_PATH,
            REMOTE_EXECUTOR_PATH,
            PROJECT_DOCUMENT_PREVIEW_PATH,
            BOOKMARK_SOURCES_PATH,
            HISTORY_SOURCES_PATH,
            USAGE_REPORT_PATH,
            EXTENSIONS_PATH,
            MEDIA_PREFS_PATH,
            TAB_SLEEP_PATH,
            ADBLOCK_PATH,
            SHORTCUTS_PATH,
            FRAME_PATH,
            FRAME_SUGGEST_PATH,
        ] {
            let plan = route("POST", path, "", otr_context, Ok(b"{}".to_vec()), None);
            assert!(
                matches!(plan, Plan::Ready(reply) if reply.status == 403 && reply.body.contains("OffTheRecordRestricted")),
                "path {path} should be rejected for OTR"
            );
        }

        // Allowed routes must NOT be rejected with OffTheRecordRestricted
        assert!(is_off_the_record_allowed_route("/v1/ping"));
        assert!(is_off_the_record_allowed_route("/v1/ready"));
        assert!(is_off_the_record_allowed_route(STARTUP_PAGES_PATH));
        for (method, path) in [
            ("POST", "/v1/ready"),
            ("OPTIONS", "/v1/command"),
        ] {
            let plan = route(method, path, "", otr_context, Ok(b"{}".to_vec()), None);
            assert!(
                !matches!(&plan, Plan::Ready(reply) if reply.body.contains("OffTheRecordRestricted")),
                "allowed path {path} must not be blocked by OTR restriction"
            );
        }
    }

    #[test]
    fn remote_executor_route_requires_exact_remote_tasks_page_and_blocks_command_bypass() {
        let origin = config::shell_origin();
        let remote_url = format!("{origin}/remote-tasks.html");
        let page = restricted_page(&remote_url, true);
        assert!(page == Some(RestrictedPage::RemoteTasks));

        let payload = r#"{"type":"naru_remote_executor","action":"status","command_id":"cmd-1"}"#;
        assert!(matches!(
            request(&origin, REMOTE_EXECUTOR_PATH, page, payload),
            Plan::RemoteExecutor { browser_id: 1, .. }
        ));

        for denied in [
            request(&origin, REMOTE_EXECUTOR_PATH, None, payload),
            request(&origin, REMOTE_EXECUTOR_PATH, Some(RestrictedPage::Vault), payload),
            request(&origin, REMOTE_EXECUTOR_PATH, Some(RestrictedPage::CloudSync), payload),
            request(&origin, REMOTE_EXECUTOR_PATH, Some(RestrictedPage::DeviceManagement), payload),
            request(&origin, REMOTE_EXECUTOR_PATH, Some(RestrictedPage::Settings), payload),
            request("https://example.test", REMOTE_EXECUTOR_PATH, page, payload),
            request(&origin, "/v1/command", page, payload),
            route(
                "POST",
                REMOTE_EXECUTOR_PATH,
                "q=1",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(payload.as_bytes().to_vec()),
                None,
            ),
            route(
                "POST",
                REMOTE_EXECUTOR_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: restricted_page(&remote_url, false),
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(payload.as_bytes().to_vec()),
                None,
            ),
            route(
                "POST",
                REMOTE_EXECUTOR_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page,
                    browser_id: None,
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(payload.as_bytes().to_vec()),
                None,
            ),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }
    }

    #[test]
    fn settings_update_check_and_diagnostics_routes_enforce_surface_method_and_concurrency() {
        let origin = config::shell_origin();
        let settings_url = format!("{origin}/settings.html#about");
        let settings_page = restricted_page(&settings_url, true);
        assert!(settings_page == Some(RestrictedPage::Settings));
        assert!(restricted_page(&settings_url, false).is_none());

        assert!(matches!(
            request(&origin, UPDATE_CHECK_PATH, settings_page, r#"{"action":"status"}"#),
            Plan::UpdateCheck { browser_id: 1, .. }
        ));
        assert!(matches!(
            request(&origin, DIAGNOSTICS_PATH, settings_page, r#"{"action":"run"}"#),
            Plan::Diagnostics { browser_id: 1, .. }
        ));

        for path in [UPDATE_CHECK_PATH, DIAGNOSTICS_PATH] {
            let get_plan = route(
                "GET",
                path,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: settings_page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            );
            assert!(matches!(get_plan, Plan::Ready(reply) if reply.status == 405), "{path}");

            for denied in [
                request(&origin, path, None, "{}"),
                request(&origin, path, Some(RestrictedPage::Vault), "{}"),
                request(&origin, path, Some(RestrictedPage::Profiles), "{}"),
                request("https://example.test", path, settings_page, "{}"),
                route(
                    "POST",
                    path,
                    "q=1",
                    RequestContext {
                        without_frame: false,
                        initiator: &origin,
                        page: settings_page,
                        browser_id: Some(1),
                        document_frame_id: None,
                        is_off_the_record: false,
                    },
                    Ok(b"{}".to_vec()),
                    None,
                ),
            ] {
                assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403), "{path}");
            }
        }

        let guard = InFlightGuard::try_acquire(&UPDATE_CHECK_IN_FLIGHT).expect("first acquire");
        assert!(InFlightGuard::try_acquire(&UPDATE_CHECK_IN_FLIGHT).is_none());
        drop(guard);
        assert!(InFlightGuard::try_acquire(&UPDATE_CHECK_IN_FLIGHT).is_some());

        let parsed = host_vault_autofill::parse_verify_tab_autofill_request(
            br#"{"action":"verify_tab_autofill","saved_origin":"https://login.example","field_type":"password","tab_id":42}"#,
        )
        .expect("valid request")
        .expect("matched verify_tab_autofill");
        assert_eq!(parsed.saved_origin, "https://login.example");
        assert_eq!(parsed.tab_id, Some(42));

        assert!(host_vault_autofill::parse_verify_tab_autofill_request(
            br#"{"action":"lock_status"}"#,
        )
        .unwrap()
        .is_none());
        assert!(host_vault_autofill::parse_verify_tab_autofill_request(
            br#"{"action":"verify_tab_autofill","saved_origin":"https://login.example","field_type":"password","extra":1}"#,
        )
        .is_err());
        assert!(host_vault_autofill::parse_verify_tab_autofill_request(
            br#"{"action":"verify_tab_autofill","saved_origin":"https://login.example","field_type":"password","tab_id":0}"#,
        )
        .is_err());
        assert!(host_vault_autofill::parse_verify_tab_autofill_request(
            "{\"action\":\"verify_tab_autofill\",\"saved_origin\":\"https://login.example\u{202E}\",\"field_type\":\"password\"}".as_bytes(),
        )
        .is_err());
    }

    #[test]
    fn channels_and_payment_policy_routes_enforce_surface_method_and_fill_parse() {
        let origin = config::shell_origin();
        let settings_page = restricted_page(&format!("{origin}/settings.html#devices"), true);
        let vault_page = restricted_page(&format!("{origin}/vault.html"), true);

        assert!(matches!(
            request(&origin, CHANNELS_PATH, settings_page, r#"{"action":"list"}"#),
            Plan::Channels { browser_id: 1, .. }
        ));
        assert!(matches!(
            request(&origin, PAYMENT_POLICY_PATH, vault_page, r#"{"action":"list"}"#),
            Plan::PaymentPolicy { browser_id: 1, .. }
        ));

        let get_channels = route(
            "GET",
            CHANNELS_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: settings_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_channels, Plan::Ready(reply) if reply.status == 405));

        let get_payment = route(
            "GET",
            PAYMENT_POLICY_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: vault_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_payment, Plan::Ready(reply) if reply.status == 405));

        for denied in [
            request(&origin, CHANNELS_PATH, vault_page, "{}"),
            request(&origin, CHANNELS_PATH, None, "{}"),
            request("https://example.test", CHANNELS_PATH, settings_page, "{}"),
            request(&origin, PAYMENT_POLICY_PATH, settings_page, "{}"),
            request(&origin, PAYMENT_POLICY_PATH, None, "{}"),
            request("https://example.test", PAYMENT_POLICY_PATH, vault_page, "{}"),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }

        // P7-2 BrowserSettings: allows GET and POST strictly from Settings non-OTR page.
        assert!(matches!(
            route(
                "GET",
                BROWSER_SETTINGS_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: settings_page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::BrowserSettings { browser_id: 1, method_get: true, .. }
        ));
        assert!(matches!(
            request(&origin, BROWSER_SETTINGS_PATH, settings_page, r#"{"action":"set_search_engine","id":"google"}"#),
            Plan::BrowserSettings { browser_id: 1, method_get: false, .. }
        ));
        assert!(matches!(
            route(
                "GET",
                BROWSER_SETTINGS_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: settings_page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: true,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 403
        ));
        for denied_ctx in [
            request(&origin, BROWSER_SETTINGS_PATH, vault_page, "{}"),
            request(&origin, BROWSER_SETTINGS_PATH, None, "{}"),
            request("https://example.test", BROWSER_SETTINGS_PATH, settings_page, "{}"),
        ] {
            assert!(matches!(denied_ctx, Plan::Ready(reply) if reply.status == 403));
        }

        // P2/P3 settings-restricted endpoints: Extensions, MediaPrefs, TabSleep, Adblock.
        assert!(matches!(
            request(&origin, EXTENSIONS_PATH, settings_page, r#"{"action":"list"}"#),
            Plan::Extensions { browser_id: 1, .. }
        ));
        assert!(matches!(
            request(&origin, MEDIA_PREFS_PATH, settings_page, r#"{"action":"status"}"#),
            Plan::MediaPrefs { browser_id: 1, .. }
        ));
        assert!(matches!(
            request(&origin, TAB_SLEEP_PATH, settings_page, r#"{"action":"status"}"#),
            Plan::TabSleep { browser_id: 1, .. }
        ));
        assert!(matches!(
            request(&origin, ADBLOCK_PATH, settings_page, r#"{"action":"status"}"#),
            Plan::Adblock { browser_id: 1, .. }
        ));
        for p in [EXTENSIONS_PATH, MEDIA_PREFS_PATH, TAB_SLEEP_PATH, ADBLOCK_PATH] {
            let get_plan = route(
                "GET",
                p,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: settings_page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            );
            assert!(matches!(get_plan, Plan::Ready(reply) if reply.status == 405));
            for denied_ctx in [
                request(&origin, p, vault_page, "{}"),
                request(&origin, p, None, "{}"),
                request("https://example.test", p, settings_page, "{}"),
            ] {
                assert!(matches!(denied_ctx, Plan::Ready(reply) if reply.status == 403));
            }
        }

        let parsed_fill = crate::autofill_inject::parse_fill_focused_field_request(
            br#"{"action":"fill_focused_field","entry_name":"GitHub","saved_origin":"https://github.com","field_type":"password","tab_id":9}"#,
        )
        .expect("valid fill request")
        .expect("matched fill_focused_field");
        assert_eq!(parsed_fill.entry_name, "GitHub");
        assert_eq!(parsed_fill.saved_origin, "https://github.com");
        assert_eq!(parsed_fill.tab_id, Some(9));

        // Staged checkout approval rejects unauthenticated/mismatched confirm and consumes once on match.
        let pdir = std::env::temp_dir().join(format!("naru-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&pdir);
        std::fs::create_dir_all(&pdir).expect("temp dir");
        let now_inst = Instant::now();
        let unapproved = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-unseen","card_id":"primary","merchant_origin":"https://shop.example","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::consume_and_verify_checkout_approval(&pdir, 11, unapproved, 0, now_inst).is_err());

        let mk_staged = |exp: Instant| host_payment_policy::StagedCheckoutApproval {
            profile_dir: pdir.clone(),
            owner: 11,
            card_id: "primary".into(),
            card_label: "Main Card".into(),
            last4: "4242".into(),
            merchant_origin: "https://shop.example".into(),
            amount_minor: 1000,
            currency: "KRW".into(),
            lock_epoch: 5,
            expires_at: exp,
        };

        host_payment_policy::stage_checkout_approval("chk-staged-1".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let ok_confirm = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-staged-1","card_id":"primary","merchant_origin":"https://shop.example:443","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::consume_and_verify_checkout_approval(&pdir, 22, ok_confirm, 5, now_inst).is_err());

        host_payment_policy::stage_checkout_approval("chk-staged-2".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let ok2 = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-staged-2","card_id":"primary","merchant_origin":"https://shop.example:443","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::consume_and_verify_checkout_approval(&pdir, 11, ok2, 5, now_inst).is_ok());
        assert!(host_payment_policy::consume_and_verify_checkout_approval(&pdir, 11, ok2, 5, now_inst).is_err());

        // Set up real non-secret PaymentPolicy card for native confirmation + ledger integration checks.
        let upsert_card = br#"{"action":"upsert_card","card":{"card_id":"primary","label":"Main Card","last4":"4242","brand":"visa","exp_month":12,"exp_year":2030,"currency":"KRW","per_tx_limit_minor":50000,"daily_limit_minor":100000,"monthly_limit_minor":500000,"allowed_merchants":["https://shop.example"],"enabled":true}}"#;
        naru_browser::shell_core::vault::payment_policy::handle_request(&pdir, upsert_card)
            .expect("upsert card");

        // 1. JS approved=true + OS modal=false -> MUST record user_denied (NEVER user_approved).
        host_payment_policy::stage_checkout_approval("chk-deny-modal".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let deny_req = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-deny-modal","card_id":"primary","merchant_origin":"https://shop.example","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        let deny_res = host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            deny_req,
            || now_inst,
            |_| 5,
            |_, _, _| Ok(false),
        )
        .expect("modal deny still records decision cleanly");
        assert_eq!(deny_res["entry"]["outcome"], "user_denied");

        // 2. JS approved=true + OS modal=true within TTL & same lock_epoch -> user_approved once; replay rejected.
        host_payment_policy::stage_checkout_approval("chk-approve-modal".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let approve_req = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-approve-modal","card_id":"primary","merchant_origin":"https://shop.example:443","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        let ok_res = host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            approve_req,
            || now_inst,
            |_| 5,
            |_, staged, cid| {
                assert_eq!(cid, "chk-approve-modal");
                assert_eq!(staged.last4, "4242");
                Ok(true)
            },
        )
        .expect("modal approval records user_approved");
        assert_eq!(ok_res["entry"]["outcome"], "user_approved");
        assert!(host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            approve_req,
            || now_inst,
            |_| 5,
            |_, _, _| Ok(true),
        )
        .is_err());

        // 3. Amount or merchant_origin tamper -> rejected with 0 rows added.
        host_payment_policy::stage_checkout_approval("chk-tamper".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let tamper_amt = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-tamper","card_id":"primary","merchant_origin":"https://shop.example","amount_minor":9999,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            tamper_amt,
            || now_inst,
            |_| 5,
            |_, _, _| Ok(true),
        )
        .is_err());

        // 4. Modal confirms AFTER TTL expiry -> rejected with 0 user_approved rows added.
        let clock = std::cell::Cell::new(now_inst);
        host_payment_policy::stage_checkout_approval("chk-ttl-expire".into(), mk_staged(now_inst + Duration::from_secs(30)), now_inst);
        let ttl_req = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-ttl-expire","card_id":"primary","merchant_origin":"https://shop.example","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            ttl_req,
            || clock.get(),
            |_| 5,
            |_, _, _| {
                clock.set(now_inst + Duration::from_secs(31));
                Ok(true)
            },
        )
        .is_err());

        // 5. Vault lock_epoch increments while modal is open -> rejected with 0 user_approved rows added.
        let epoch = std::cell::Cell::new(5u64);
        host_payment_policy::stage_checkout_approval("chk-epoch-bump".into(), mk_staged(now_inst + Duration::from_secs(60)), now_inst);
        let epoch_req = br#"{"action":"confirm_checkout","request":{"checkout_id":"chk-epoch-bump","card_id":"primary","merchant_origin":"https://shop.example","amount_minor":1000,"currency":"KRW"},"approved":true}"#;
        assert!(host_payment_policy::execute_confirm_checkout_with(
            &pdir,
            11,
            epoch_req,
            || now_inst,
            |_| epoch.get(),
            |_, _, _| {
                epoch.set(6);
                Ok(true)
            },
        )
        .is_err());

        let ledger_res = naru_browser::shell_core::vault::payment_policy::handle_request(
            &pdir,
            br#"{"action":"list"}"#,
        )
        .expect("list ledger");
        assert_eq!(ledger_res["ledgerCount"], 2);
        assert_eq!(ledger_res["ledger"][0]["checkout_id"], "chk-deny-modal");
        assert_eq!(ledger_res["ledger"][0]["outcome"], "user_denied");
        assert_eq!(ledger_res["ledger"][1]["checkout_id"], "chk-approve-modal");
        assert_eq!(ledger_res["ledger"][1]["outcome"], "user_approved");
        let _ = std::fs::remove_dir_all(&pdir);
    }

    #[test]
    fn v130_activity_digest_vault_sync_gate_and_channels_worker_routes() {
        let origin = config::shell_origin();
        let activity_page = restricted_page(&format!("{origin}/context-activity.html"), true);
        let settings_page = restricted_page(&format!("{origin}/settings.html#devices"), true);
        let vault_page = restricted_page(&format!("{origin}/vault.html"), true);

        // 1. /v1/activity-digest routing & surface gates
        assert!(matches!(
            request(&origin, ACTIVITY_DIGEST_PATH, activity_page, r#"{"action":"build_digest"}"#),
            Plan::ActivityDigest { browser_id: 1, .. }
        ));
        let get_digest = route(
            "GET",
            ACTIVITY_DIGEST_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: activity_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_digest, Plan::Ready(reply) if reply.status == 405));
        for denied in [
            request(&origin, ACTIVITY_DIGEST_PATH, settings_page, "{}"),
            request(&origin, ACTIVITY_DIGEST_PATH, vault_page, "{}"),
            request(&origin, ACTIVITY_DIGEST_PATH, None, "{}"),
            request("https://example.test", ACTIVITY_DIGEST_PATH, activity_page, "{}"),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }

        // Strict JSON validation: reject forged samples, unknown keys, non-bool include_ocr, out-of-range max_items, and BiDi excluded_origins.
        assert!(activity_digest_request(
            br#"{"action":"build_digest","samples":[{"title":"forged"}]}"#
        )
        .is_err());
        assert!(activity_digest_request(
            br#"{"action":"build_digest","include_ocr":"yes"}"#
        )
        .is_err());
        assert!(activity_digest_request(
            br#"{"action":"build_digest","max_items":0}"#
        )
        .is_err());
        assert!(activity_digest_request(
            br#"{"action":"build_digest","max_items":99}"#
        )
        .is_err());
        assert!(activity_digest_request(
            "{\"action\":\"build_digest\",\"excluded_origins\":[\"https://ok.example\\u202E\"]}".as_bytes()
        )
        .is_err());
        assert!(activity_digest_request(br#"{"action":"other"}"#).is_err());

        // 2. /v1/vault oversized gate allows ONLY import_sync_envelope
        assert!(is_oversized_sync_import_action(
            br#"{"action":"import_sync_envelope","envelope":{}}"#
        ));
        assert!(!is_oversized_sync_import_action(
            br#"{"action":"fill_focused_field","entry_name":"x"}"#
        ));
        assert!(!is_oversized_sync_import_action(br#"{"action":"copy","name":"x"}"#));
        assert!(!is_oversized_sync_import_action(br#"[]"#));
        assert!(!is_oversized_sync_import_action(b"not json"));

        // 3. /v1/channels worker_status, worker_stop, worker_poll_now, worker_start gates & list enrichment
        let pdir = std::env::temp_dir().join(format!("naru-ch-worker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&pdir);
        std::fs::create_dir_all(&pdir).expect("temp dir");

        let status = handle_channels_host_request(&pdir, br#"{"action":"worker_status"}"#)
            .expect("worker_status");
        assert_eq!(status["ok"], true);
        assert_eq!(status["workerStatus"]["state"], "stopped");

        let stopped = handle_channels_host_request(&pdir, br#"{"action":"worker_stop"}"#)
            .expect("worker_stop");
        assert_eq!(stopped["ok"], true);
        assert_eq!(stopped["workerStatus"]["state"], "stopped");

        assert!(handle_channels_host_request(&pdir, br#"{"action":"worker_poll_now"}"#).is_err());
        assert!(handle_channels_host_request(
            &pdir,
            br#"{"action":"worker_status","extra":1}"#
        )
        .is_err());
        assert!(handle_channels_host_request(
            &pdir,
            br#"{"action":"worker_start","poll_interval_secs":2}"#
        )
        .is_err());
        assert!(handle_channels_host_request(
            &pdir,
            br#"{"action":"worker_start","max_events_per_cycle":0}"#
        )
        .is_err());
        assert!(handle_channels_host_request(
            &pdir,
            br#"{"action":"worker_start","bogus":true}"#
        )
        .is_err());
        // No saved device token in fresh profile -> fails closed cleanly
        assert!(handle_channels_host_request(&pdir, br#"{"action":"worker_start"}"#).is_err());

        let listed = handle_channels_host_request(&pdir, br#"{"action":"list"}"#)
            .expect("channels list");
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["workerStatus"]["state"], "stopped");

        // 4. B-1: host autofill TotpCode dispatches fail-closed through checkout_live_totp_for_host
        assert!(host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "GitHub TOTP",
            "",
            naru_browser::shell_core::vault::autofill_guard::AutofillFieldKind::TotpCode,
            59,
            std::time::Instant::now(),
        )
        .is_err());
        let http_err = host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "GitHub TOTP",
            "http://github.com",
            naru_browser::shell_core::vault::autofill_guard::AutofillFieldKind::TotpCode,
            59,
            std::time::Instant::now(),
        )
        .unwrap_err();
        assert!(http_err.contains("HTTPS") || http_err.contains("오리진"), "unexpected err: {http_err}");
        let missing_err = host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "GitHub TOTP",
            "https://github.com",
            naru_browser::shell_core::vault::autofill_guard::AutofillFieldKind::TotpCode,
            59,
            std::time::Instant::now(),
        )
        .unwrap_err();
        assert!(missing_err.contains("TOTP"), "expected TOTP checkout error: {missing_err}");

        let _ = std::fs::remove_dir_all(&pdir);
    }

    #[test]
    fn v140_page_translate_routes_and_track4_checkout_guards() {
        use naru_browser::shell_core::vault::autofill_guard::AutofillFieldKind;

        let origin = config::shell_origin();
        let sidepanel_page = restricted_page(&format!("{origin}/sidepanel.html"), true);
        let sidepanel_q_page = restricted_page(&format!("{origin}/sidepanel.html?tab=1#top"), true);
        let sidepanel_subframe = restricted_page(&format!("{origin}/sidepanel.html"), false);
        let vault_page = restricted_page(&format!("{origin}/vault.html"), true);

        assert!(matches!(sidepanel_page, Some(RestrictedPage::SidePanel)));
        assert!(matches!(sidepanel_q_page, Some(RestrictedPage::SidePanel)));
        assert!(sidepanel_subframe.is_none());

        assert!(matches!(
            request(&origin, PAGE_TRANSLATE_PATH, sidepanel_page, r#"{"action":"status"}"#),
            Plan::PageTranslate { browser_id: 1, .. }
        ));

        let get_res = route(
            "GET",
            PAGE_TRANSLATE_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_res, Plan::Ready(reply) if reply.status == 405));

        let otr_res = route(
            "POST",
            PAGE_TRANSLATE_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: true,
            },
            Ok(br#"{"action":"status"}"#.to_vec()),
            None,
        );
        assert!(matches!(otr_res, Plan::Ready(reply) if reply.status == 403));

        for denied in [
            request(&origin, PAGE_TRANSLATE_PATH, vault_page, "{}"),
            request(&origin, PAGE_TRANSLATE_PATH, None, "{}"),
            request("https://evil.example", PAGE_TRANSLATE_PATH, sidepanel_page, "{}"),
        ] {
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }

        let too_large = route(
            "POST",
            PAGE_TRANSLATE_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Err(BodyFault::TooLarge),
            None,
        );
        assert!(matches!(too_large, Plan::Ready(reply) if reply.status == 400));

        // Track 4: Card & Identity host autofill checkout fail closed on empty/HTTP/missing targets
        let pdir = std::env::temp_dir().join(format!("naru-v140-api-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&pdir);
        std::fs::create_dir_all(&pdir).expect("temp dir");

        assert!(host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "primary",
            "",
            AutofillFieldKind::CardNumber,
            1_800_000_000,
            std::time::Instant::now(),
        )
        .is_err());
        assert!(host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "primary",
            "http://shop.example",
            AutofillFieldKind::CardNumber,
            1_800_000_000,
            std::time::Instant::now(),
        )
        .is_err());
        assert!(host_vault_autofill::checkout_host_autofill_secret(
            &pdir,
            "00000000-0000-4000-8000-000000000001",
            "https://shop.example",
            AutofillFieldKind::IdentityFullName,
            1_800_000_000,
            std::time::Instant::now(),
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&pdir);
    }

    #[test]
    fn frame_route_enforces_origin_surface_and_vault_hash_matching() {
        let origin = config::shell_origin();
        let frame_page = restricted_page(&format!("{origin}/frame-shell.html?pane=topbar&win=1"), true);
        let vault_hash = restricted_page(&format!("{origin}/vault.html#passkeys"), true);
        let sidepanel_page = restricted_page(&format!("{origin}/sidepanel.html?framed=1"), true);
        assert!(matches!(frame_page, Some(RestrictedPage::FrameChrome)));
        assert!(matches!(vault_hash, Some(RestrictedPage::Vault)));

        let get_ok = route(
            "GET",
            FRAME_PATH,
            "win=1",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: frame_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_ok, Plan::Ready(reply) if reply.status == 200));

        let close_from_sidepanel = route(
            "POST",
            FRAME_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(br#"{"action":"close_window"}"#.to_vec()),
            None,
        );
        assert!(matches!(close_from_sidepanel, Plan::Ready(reply) if reply.status == 403));

        let sidepanel_get = route(
            "GET",
            FRAME_PATH,
            "win=2",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        match sidepanel_get {
            Plan::Ready(reply) => {
                assert_eq!(reply.status, 200);
                let parsed: serde_json::Value = serde_json::from_str(&reply.body).expect("json");
                assert_eq!(parsed["ok"], true);
                assert!(parsed.get("window").is_none());
                assert!(parsed.get("vault").is_none());
            }
            _ => panic!("expected ready reply for non-FrameChrome /v1/frame"),
        }

        for denied_body in [
            br#"{"action":"navigate","url":"https://example.com"}"#.as_slice(),
            br#"{"action":"reopen_tab"}"#.as_slice(),
            br#"{"window_id":2,"action":"set_sidepanel_open","open":true}"#.as_slice(),
        ] {
            let denied = route(
                "POST",
                FRAME_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: sidepanel_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(denied_body.to_vec()),
                None,
            );
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403));
        }

        for allowed_create_tab_body in [
            br#"{"action":"create_tab","url":"https://example.com/doc.pdf#page=14","activate":true}"#.as_slice(),
            br#"{"action":"create_tab","url":"http://127.0.0.1:43210/doc.pdf#page=14","activate":true}"#.as_slice(),
        ] {
            let allowed_create_tab = route(
                "POST",
                FRAME_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: sidepanel_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(allowed_create_tab_body.to_vec()),
                None,
            );
            assert!(!matches!(
                &allowed_create_tab,
                Plan::Ready(reply) if reply.status == 403 || reply.status == 400
            ));
        }

        for denied_create_tab in [
            br#"{"action":"create_tab","url":"chrome://settings/"}"#.as_slice(),
            br#"{"action":"create_tab","url":"file:///C:/secret.pdf"}"#.as_slice(),
            br#"{"action":"create_tab","url":"https://api.naru.invalid/v1/vault"}"#.as_slice(),
            br#"{"window_id":2,"action":"create_tab","url":"https://example.com/"}"#.as_slice(),
        ] {
            let denied = route(
                "POST",
                FRAME_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: sidepanel_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(denied_create_tab.to_vec()),
                None,
            );
            assert!(matches!(denied, Plan::Ready(reply) if reply.status == 403 || reply.status == 400));
        }

        let evil_get = route(
            "GET",
            FRAME_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: "https://evil.example",
                page: frame_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(evil_get, Plan::Ready(reply) if reply.status == 403));
    }

    #[test]
    fn shortcuts_route_requires_settings_page_and_validates_conflicts() {
        let origin = config::shell_origin();
        let settings_page = restricted_page(&format!("{origin}/settings.html#appearance"), true);
        let vault_page = restricted_page(&format!("{origin}/vault.html"), true);
        let frame_page = restricted_page(&format!("{origin}/frame-shell.html?pane=topbar"), true);
        assert!(matches!(settings_page, Some(RestrictedPage::Settings)));

        let get_ok = route(
            "GET",
            SHORTCUTS_PATH,
            "",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: settings_page,
                browser_id: Some(9),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(get_ok, Plan::Shortcuts { browser_id: 9, method_get: true, .. }));

        for denied in [vault_page, frame_page, None] {
            let plan = route(
                "POST",
                SHORTCUTS_PATH,
                "",
                RequestContext {
                    without_frame: false,
                    initiator: &origin,
                    page: denied,
                    browser_id: Some(9),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(br#"{"action":"list"}"#.to_vec()),
                None,
            );
            assert!(matches!(plan, Plan::Ready(reply) if reply.status == 403));
        }

        let tmp = std::env::temp_dir().join(format!("naru-shortcuts-api-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");

        let reply_get = handle_shortcuts_host_request(&tmp, Some(42), true, b"");
        assert_eq!(reply_get.status, 200);
        let parsed: serde_json::Value = serde_json::from_str(&reply_get.body).expect("json");
        assert_eq!(parsed["ok"], true);
        assert!(parsed["shortcuts"].as_array().is_some_and(|a| !a.is_empty()));

        // Conflict with existing CloseTab (Ctrl+W) when assigning NewTab to Ctrl+W -> 409 Conflict.
        let conflict = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"set","command":"new_tab","chord":{"ctrl":true,"alt":false,"shift":false,"code":"KeyW"}}"#,
        );
        assert_eq!(conflict.status, 409);

        // System reserved Alt+F4 -> 409 Conflict.
        let reserved = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"set","command":"new_tab","chord":{"ctrl":false,"alt":true,"shift":false,"code":"F4"}}"#,
        );
        assert_eq!(reserved.status, 409);

        // Structural frame accelerator Ctrl+K -> 409 Conflict.
        let structural_k = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"set","command":"new_tab","chord":{"ctrl":true,"alt":false,"shift":false,"code":"KeyK"}}"#,
        );
        assert_eq!(structural_k.status, 409);

        let structural_split = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"set","command":"new_tab","chord":{"ctrl":true,"alt":false,"shift":true,"code":"KeyS"}}"#,
        );
        assert_eq!(structural_split.status, 409);

        let rec_on = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"recording","active":true}"#,
        );
        assert_eq!(rec_on.status, 200);
        let rec_off = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"recording","active":false}"#,
        );
        assert_eq!(rec_off.status, 200);

        // Valid custom assignment -> 200 OK & persisted.
        let valid = handle_shortcuts_host_request(
            &tmp,
            Some(42),
            false,
            br#"{"action":"set","command":"open_mini_popup","chord":{"ctrl":true,"alt":true,"shift":false,"code":"KeyM"}}"#,
        );
        assert_eq!(valid.status, 200);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn frame_suggest_route_requires_frame_chrome_origin_and_returns_200_for_frame() {
        let origin = config::shell_origin();
        let frame_url = format!("{origin}/frame-shell.html?pane=topbar&win=1");
        let sidepanel_url = format!("{origin}/sidepanel.html");
        let frame_page = restricted_page(&frame_url, true);
        let sidepanel_page = restricted_page(&sidepanel_url, true);

        let denied = route(
            "GET",
            FRAME_SUGGEST_PATH,
            "q=rust",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: sidepanel_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        match denied {
            Plan::Ready(reply) => assert_eq!(reply.status, 403),
            _ => panic!("expected 403 for non-FrameChrome /v1/frame-suggest"),
        }

        let allowed = route(
            "GET",
            FRAME_SUGGEST_PATH,
            "q=rust%20views",
            RequestContext {
                without_frame: false,
                initiator: &origin,
                page: frame_page,
                browser_id: Some(7),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        match allowed {
            Plan::Ready(reply) => {
                assert_eq!(reply.status, 200);
                let parsed: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
                assert_eq!(parsed["ok"], true);
                assert_eq!(parsed["query"], "rust views");
            }
            _ => panic!("expected 200 for FrameChrome /v1/frame-suggest"),
        }
    }

    #[test]
    fn attach_file_blocks_otr_vault_naru_api_and_wda_protected_sources() {
        let origin = config::shell_origin();
        let attach_for = |page, without_frame, is_off_the_record, provenance: AttachmentProvenance| {
            route(
                "POST",
                ATTACH_FILE_PATH,
                "",
                RequestContext {
                    without_frame,
                    initiator: &origin,
                    page,
                    browser_id: Some(1),
                    document_frame_id: None,
                    is_off_the_record,
                },
                Ok(b"\x89PNG\r\n\x1a\n".to_vec()),
                Some(UploadHeaders::Attachment {
                    name: "shot.png".into(),
                    content_type: "image/png".into(),
                    pasted: false,
                    browser_id: Some(1),
                    provenance,
                }),
            )
        };

        // 1. Conversation / SidePanel / MiniChat 정상 웹 출처는 Plan::AttachFile 진입.
        for ok_page in [
            Some(RestrictedPage::Conversation),
            Some(RestrictedPage::SidePanel),
            Some(RestrictedPage::MiniChat),
        ] {
            assert!(matches!(
                attach_for(
                    ok_page,
                    false,
                    false,
                    AttachmentProvenance {
                        source_url: Some("https://example.com/chart".into()),
                        ..AttachmentProvenance::default()
                    },
                ),
                Plan::AttachFile { .. }
            ));
        }

        // 2. Vault / iframe(page=None) / Settings / service-worker / OTR 표면 차단.
        for bad in [
            attach_for(Some(RestrictedPage::Vault), false, false, AttachmentProvenance::default()),
            attach_for(None, false, false, AttachmentProvenance::default()),
            attach_for(Some(RestrictedPage::Settings), false, false, AttachmentProvenance::default()),
            attach_for(Some(RestrictedPage::Conversation), true, false, AttachmentProvenance::default()),
            attach_for(Some(RestrictedPage::Conversation), false, true, AttachmentProvenance::default()),
        ] {
            assert!(matches!(bad, Plan::Ready(reply) if reply.status == 403));
        }

        // 3. 특권 내부 오리진(naru-api.localhost, 서브도메인, chrome-extension://) 및 Vault 출처 차단.
        for blocked_url in [
            "https://naru-api.localhost/v1/state",
            "https://sub.naru-api.localhost/secret.png",
            "chrome-extension://abcdefghijklmnop/vault.html",
            "file:///C:/secret.png",
        ] {
            let blocked = attach_for(
                Some(RestrictedPage::SidePanel),
                false,
                false,
                AttachmentProvenance {
                    source_url: Some(blocked_url.into()),
                    ..AttachmentProvenance::default()
                },
            );
            assert!(
                matches!(blocked, Plan::Ready(reply) if reply.status == 403 && reply.body.contains(SENSITIVE_IMAGE_BLOCKED)),
                "blocked_url={blocked_url}"
            );
        }

        let vault_marked = attach_for(
            Some(RestrictedPage::Conversation),
            false,
            false,
            AttachmentProvenance {
                source_vault: true,
                ..AttachmentProvenance::default()
            },
        );
        assert!(matches!(vault_marked, Plan::Ready(reply) if reply.status == 403));

        // 4. Fail-Closed HWND WDA 검증: invalid/0 HWND는 보호 대상으로 차단.
        assert!(naru_browser::ai::claude_image::is_window_capture_protected(0));

        // 5. ai_context_region ->CheckedRegionCommand 및 OTR/Vault 차단 검증.
        let conv_origin = format!("{}/conversation.html", config::shell_origin());
        let vault_origin = format!("{}/vault.html", config::shell_origin());
        let region_cmd = br#"{"type":"ai_context_region","target_id":"T1"}"#.to_vec();
        let region_ok = command_plan(
            Ok(region_cmd.clone()),
            false,
            RequestContext {
                without_frame: false,
                initiator: &conv_origin,
                page: Some(RestrictedPage::Conversation),
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
        );
        assert!(matches!(
            region_ok,
            Plan::CheckedRegionCommand {
                browser_id: Some(1),
                target_id: Some(ref tid),
                ..
            } if tid == "T1"
        ));
        assert!(!naru_browser::ai::claude_image::is_visible_window(0));
        let region_otr = command_plan(
            Ok(region_cmd.clone()),
            false,
            RequestContext {
                without_frame: false,
                initiator: &conv_origin,
                page: Some(RestrictedPage::Conversation),
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: true,
            },
        );
        assert!(matches!(region_otr, Plan::Ready(reply) if reply.status == 403));
        let region_vault = command_plan(
            Ok(region_cmd),
            false,
            RequestContext {
                without_frame: false,
                initiator: &vault_origin,
                page: Some(RestrictedPage::Vault),
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: false,
            },
        );
        assert!(matches!(region_vault, Plan::Ready(reply) if reply.status == 403));

        // 6. vault_lock_summary는 미초기화 시 CEF I/O 스레드에서 동기 디스크 읽기 없이 원자적 (false, false) 반환.
        assert_eq!(decode_vault_summary_bits(0), (false, false));
        assert_eq!(vault_lock_summary(), (false, false));

        // 7. GetClipboardSequenceNumber 기반 Vault/OTR 오염 추적 및 타 앱 재복사 시 자동 해제.
        crate::tabs::reset_clipboard_taint_for_test();
        assert!(!crate::tabs::check_clipboard_tainted_at_seq(10));
        crate::tabs::update_clipboard_taint_with_seq(10, true);
        // 민감 표면에서 seq가 10 -> 11로 증가하면 오염 마킹
        assert!(crate::tabs::check_clipboard_tainted_at_seq(11));
        crate::tabs::update_clipboard_taint_with_seq(11, false);
        // 일반 탭으로 전환해도 seq가 11 그대로면 붙여넣기 차단 유지
        assert!(crate::tabs::check_clipboard_tainted_at_seq(11));
        // 외부 앱이나 일반 웹에서 새로 복사해 seq 12로 바뀌면 오염 해제
        assert!(!crate::tabs::check_clipboard_tainted_at_seq(12));
        crate::tabs::reset_clipboard_taint_for_test();

        // 8. DevTools 보조 단축키(Ctrl+Shift+I/J/C) 및 외부 확장 단축키 충돌 예약 검증
        use naru_browser::shortcut_store::{KeyChord, Modifiers, ShortcutCommand};
        let reserved = frame_reserved_chords();
        for expected in ["KeyI", "KeyJ", "KeyC"] {
            assert!(reserved.iter().any(|(_, _, chord)| {
                chord == &KeyChord::new(Modifiers::CTRL_SHIFT, expected)
            }));
        }
        assert_eq!(
            parse_extension_shortcut_chord("Ctrl+Shift+K"),
            Some(KeyChord::new(Modifiers::CTRL_SHIFT, "KeyK"))
        );
        let root_tmp = std::env::temp_dir().join(format!("naru-ext-shortcut-{}", unix_ms()));
        let ext_dir = root_tmp.join("ext");
        let prof_dir = root_tmp.join("prof");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&prof_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"SC","version":"1.0","commands":{"trigger":{"suggested_key":{"windows":"Ctrl+Alt+U"}}}}"#,
        )
        .unwrap();
        naru_browser::browser_extensions::handle_request(
            &prof_dir,
            &serde_json::to_vec(&serde_json::json!({"action":"add_unpacked","path":ext_dir.to_string_lossy()})).unwrap(),
        )
        .unwrap();
        let ext_reserved =
            extension_reserved_chords_for_profile(ShortcutCommand::ToggleSidePanel, Some(&prof_dir));
        assert!(ext_reserved.iter().any(|(_, cmd, chord)| {
            cmd == "trigger" && chord == &KeyChord::new(Modifiers { ctrl: true, alt: true, shift: false }, "KeyU")
        }));
        assert_eq!(parse_extension_shortcut_chord("Command+Shift+U"), None);
        assert_eq!(
            parse_extension_shortcut_chord("Alt+f5"),
            Some(KeyChord::new(Modifiers { ctrl: false, alt: true, shift: false }, "F5"))
        );
        // Verify handle_shortcuts_host_request enforces 409 Conflict against active external extension shortcuts
        let conflict_reply = handle_shortcuts_host_request(
            &prof_dir,
            None,
            false,
            br#"{"action":"set","command":"toggle_side_panel","chord":{"ctrl":true,"alt":true,"shift":false,"code":"KeyU"}}"#,
        );
        assert_eq!(conflict_reply.status, 409);
        let popup_dir = root_tmp.join("popup");
        std::fs::create_dir(&popup_dir).unwrap();
        std::fs::write(
            popup_dir.join("manifest.json"),
            r#"{"manifest_version":3,"name":"Popup","version":"1.0","action":{"default_popup":"index.html"}}"#,
        ).unwrap();
        std::fs::write(popup_dir.join("index.html"), "<!doctype html>").unwrap();
        let installed = naru_browser::browser_extensions::handle_request(
            &prof_dir,
            &serde_json::to_vec(&serde_json::json!({"action":"add_unpacked","path":popup_dir})).unwrap(),
        ).unwrap();
        let id = installed["extensions"].as_array().unwrap().iter()
            .find(|extension| extension["name"] == "Popup").unwrap()["id"].as_str().unwrap();
        let set_extension = |shortcut| {
            let body = serde_json::json!({"action":"set_shortcut","id":id,"shortcut":shortcut});
            handle_extensions_host_request(&prof_dir, &serde_json::to_vec(&body).unwrap())
        };
        assert_eq!(set_extension("Alt+Shift+Q").status, 200);
        for conflict in ["Alt+Shift+Y", "Alt+Shift+F", "Ctrl+K", "Ctrl+T", "Ctrl+Alt+U"] {
            assert_eq!(set_extension(conflict).status, 409, "{conflict}");
        }
        for invalid in ["Ctrl++Shift+Q", "Ctrl+Ctrl+Q", "Meta+Q", "UnknownKey"] {
            assert_eq!(set_extension(invalid).status, 400, "{invalid}");
        }
        let enabled = naru_browser::browser_extensions::enabled_extensions(&prof_dir);
        assert_eq!(enabled.iter().find(|extension| extension.id == id).unwrap().shortcut, "Alt+Shift+Q");
        assert!(naru_browser::browser_extensions::pinned_toolbar_extensions(&prof_dir).is_empty());
        let _ = std::fs::remove_dir_all(&root_tmp);
    }

    #[test]
    fn extension_shortcut_preflight_checks_chromium_keys_and_installed_bindings() {
        use naru_browser::browser_extensions::ManagedExtension;

        let profile = std::env::temp_dir().join(format!("naru-ext-preflight-{}", unix_ms()));
        let mut installed: ManagedExtension = serde_json::from_value(serde_json::json!({
            "id":"abcdefghijklmnopabcdefghijklmnop", "path":"C:/fixture", "name":"Fixture",
            "version":"1.0", "description":"", "enabled":true, "pinned":false, "added_at_ms":0,
            "popup_path":"popup.html",
            "user_shortcut":"Ctrl+Shift+U",
            "commands":[{"command_name":"run-task", "suggested_key":"Alt+Shift+P"}],
        })).unwrap();
        let check = |extension: &ManagedExtension, shortcut| {
            validate_extension_shortcut(
                &profile,
                "other-extension",
                shortcut,
                std::slice::from_ref(extension),
            )
            .map_err(|(status, _)| status)
        };
        assert_eq!(check(&installed, "Alt+Shift+Q"), Ok(()));
        for conflict in ["Alt+Shift+Y", "Alt+Shift+F", "Ctrl+K", "Ctrl+T", "Ctrl+Shift+U", "Alt+Shift+P"] {
            assert_eq!(check(&installed, conflict), Err(409), "{conflict}");
        }
        for invalid in ["Ctrl++Shift+Q", "Ctrl+Ctrl+Q", "Meta+Q", "UnknownKey"] {
            assert_eq!(check(&installed, invalid), Err(400), "{invalid}");
        }

        installed.enabled = false;
        assert_eq!(check(&installed, "Ctrl+Shift+U"), Ok(()));
        assert_eq!(check(&installed, "Alt+Shift+P"), Ok(()));

        installed.enabled = true;
        installed.popup_path = None;
        assert_eq!(check(&installed, "Ctrl+Shift+U"), Ok(()));
        assert_eq!(check(&installed, "Alt+Shift+P"), Err(409));
    }

    #[test]
    fn extension_shortcut_ipc_rejects_unsupported_actions_and_preserves_conflicting_bindings() {
        use naru_browser::browser_extensions::{EXTENSIONS_FILE, SCHEMA_VERSION};
        use serde_json::{json, Value as JsonValue};

        let root = std::env::temp_dir().join(format!("naru-ext-action-ipc-{}", unix_ms()));
        let state_dir = root.join("naru");
        std::fs::create_dir_all(&state_dir).unwrap();
        let registry = state_dir.join(EXTENSIONS_FILE);
        let legacy_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let popup_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let before = serde_json::to_vec(&json!({
            "version": SCHEMA_VERSION,
            "extensions": [
                {
                    "id": legacy_id, "path": "C:/legacy", "name": "Legacy", "version": "1.0",
                    "description": "", "enabled": true, "pinned": false, "added_at_ms": 0,
                    "user_shortcut": "Alt+Shift+Q",
                    "commands": [{"command_name": "run-task", "suggested_key": "Alt+Shift+P"}]
                },
                {
                    "id": popup_id, "path": "C:/popup", "name": "Popup", "version": "1.0",
                    "description": "", "enabled": true, "pinned": false, "added_at_ms": 0,
                    "popup_path": "popup.html", "user_shortcut": "Alt+Shift+Q"
                }
            ]
        }))
        .unwrap();
        std::fs::write(&registry, &before).unwrap();

        let set = |id, shortcut| {
            let body = json!({"action":"set_shortcut", "id":id, "shortcut":shortcut});
            handle_extensions_host_request(&root, &serde_json::to_vec(&body).unwrap())
        };
        for shortcut in ["Alt+Shift+R", ""] {
            let reply = set(legacy_id, shortcut);
            assert_eq!(reply.status, 409);
            assert_eq!(reply.status_text, "Conflict");
            let body: JsonValue = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(body, json!({"ok":false, "error":"unsupported_action"}));
        }
        assert_eq!(set(popup_id, "Alt+Shift+P").status, 409);
        assert_eq!(std::fs::read(&registry).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn phase7_browser_settings_handler_enforces_exact_keys_types_and_concurrency() {
        let prof_dir = std::env::temp_dir().join(format!("naru-bs-host-{}", unix_ms()));
        let _ = std::fs::remove_dir_all(&prof_dir);
        std::fs::create_dir_all(&prof_dir).unwrap();

        let get_rep = handle_browser_settings_host_request(&prof_dir, true, &[]);
        assert_eq!(get_rep.status, 200);
        let get_json: serde_json::Value = serde_json::from_str(&get_rep.body).unwrap();
        assert_eq!(get_json["searchEngine"], "duckduckgo");
        assert_eq!(get_json["builtinBangs"].as_array().unwrap().len(), 8);

        // Disallowed extra fields or wrong field types rejected cleanly with 400
        for bad in [
            br#"{"action":"delete_custom_engine","keyword":"yt","url_template":"https://x.com/{query}"}"#.as_slice(),
            br#"{"action":"set_search_engine","id":123}"#.as_slice(),
            br#"{"action":"upsert_custom_engine","keyword":"a","name":"A","url_template":null}"#.as_slice(),
            br#"{"action":"upsert_custom_engine","keyword":"a","name":"A","url_template":"https://x.com/q={query}","extra":1}"#.as_slice(),
        ] {
            let err_rep = handle_browser_settings_host_request(&prof_dir, false, bad);
            assert_eq!(err_rep.status, 400, "expected 400 for {:?}", String::from_utf8_lossy(bad));
        }

        // Concurrent 10 POST upserts serialize cleanly with 0 lost updates
        let prof_arc = std::sync::Arc::new(prof_dir.clone());
        let mut threads = Vec::new();
        for i in 0..10 {
            let p = std::sync::Arc::clone(&prof_arc);
            threads.push(std::thread::spawn(move || {
                let body = serde_json::to_vec(&serde_json::json!({
                    "action": "upsert_custom_engine",
                    "keyword": format!("kw{i}"),
                    "name": format!("Custom {i}"),
                    "url_template": format!("https://search{i}.example.org/?q={{query}}"),
                }))
                .unwrap();
                let rep = handle_browser_settings_host_request(&p, false, &body);
                assert_eq!(rep.status, 200);
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let after_get = handle_browser_settings_host_request(&prof_dir, true, &[]);
        let after_json: serde_json::Value = serde_json::from_str(&after_get.body).unwrap();
        assert_eq!(after_json["customEngines"].as_array().unwrap().len(), 10);

        let _ = std::fs::remove_dir_all(&prof_dir);
    }

    #[test]
    fn phase7_workspace_sessions_and_reader_mode_routes_and_validation() {
        let origin = config::shell_origin();
        let frame_page = restricted_page(&format!("{origin}/frame-shell.html?pane=sidebar&win=1"), true);
        let reader_page = restricted_page(&format!("{origin}/reader.html?win=1"), true);
        let settings_page = restricted_page(&format!("{origin}/settings.html"), true);
        assert!(matches!(frame_page, Some(RestrictedPage::FrameChrome)));
        assert!(matches!(reader_page, Some(RestrictedPage::Reader)));

        // Workspace sessions: FrameChrome (non-OTR) only
        assert!(matches!(
            route(
                "GET",
                WORKSPACE_SESSIONS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: frame_page,
                    browser_id: Some(11),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::WorkspaceSessions { browser_id: 11, method_get: true, .. }
        ));
        for denied_page in [settings_page, reader_page, None] {
            let p = route(
                "GET",
                WORKSPACE_SESSIONS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: denied_page,
                    browser_id: Some(11),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            );
            assert!(matches!(p, Plan::Ready(reply) if reply.status == 403));
        }
        assert!(matches!(
            route(
                "POST",
                WORKSPACE_SESSIONS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: frame_page,
                    browser_id: Some(11),
                    document_frame_id: None,
                    is_off_the_record: true,
                },
                Ok(br#"{"action":"save_current","name":"test"}"#.to_vec()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 403
        ));
        assert!(matches!(
            route(
                "PUT",
                WORKSPACE_SESSIONS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: frame_page,
                    browser_id: Some(11),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 405
        ));
        assert!(matches!(
            route(
                "POST",
                WORKSPACE_SESSIONS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: frame_page,
                    browser_id: Some(11),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Err(BodyFault::TooLarge),
                None,
            ),
            Plan::Ready(reply) if reply.status == 413
        ));

        // Reader mode: FrameChrome & Reader POST only
        for allowed in [frame_page, reader_page] {
            assert!(matches!(
                route(
                    "POST",
                    READER_MODE_PATH,
                    "",
                    RequestContext {
                        initiator: &origin,
                        without_frame: false,
                        page: allowed,
                        browser_id: Some(12),
                        document_frame_id: None,
                        is_off_the_record: false,
                    },
                    Ok(br#"{"action":"enter"}"#.to_vec()),
                    None,
                ),
                Plan::ReaderMode { browser_id: 12, .. }
            ));
        }
        assert!(matches!(
            route(
                "POST",
                READER_MODE_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: settings_page,
                    browser_id: Some(12),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(br#"{"action":"enter"}"#.to_vec()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 403
        ));
        assert!(matches!(
            route(
                "GET",
                READER_MODE_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: reader_page,
                    browser_id: Some(12),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 405
        ));
        assert!(parse_reader_mode_action(br#"{"action":"enter"}"#).is_ok());
        assert!(parse_reader_mode_action(br#"{"action":"exit"}"#).is_ok());
        assert!(parse_reader_mode_action(br#"{"action":"current"}"#).is_ok());
        assert!(parse_reader_mode_action(br#"{"action":"enter","extra":1}"#).is_err());
        assert!(parse_reader_mode_action(br#"{"action":"bogus"}"#).is_err());

        // Workspace sessions strict key validation & CRUD roundtrip
        let prof_dir = std::env::temp_dir().join(format!("naru-ws-host-{}", unix_ms()));
        let _ = std::fs::remove_dir_all(&prof_dir);
        std::fs::create_dir_all(&prof_dir).unwrap();

        let save_rep = handle_workspace_sessions_with(
            &prof_dir,
            &origin,
            false,
            r#"{"action":"save_current","name":"연구 탭"}"#.as_bytes(),
            |name| {
                Ok(naru_browser::workspace_sessions::WorkspaceSession {
                    id: "ws_1".to_string(),
                    name: name.to_string(),
                    created_at_unix: 100,
                    updated_at_unix: 100,
                    active_index: 0,
                    split_index: None,
                    tabs: vec![naru_browser::workspace_sessions::WorkspaceTab {
                        url: "https://example.org".to_string(),
                        title: "Example".to_string(),
                        pinned: false,
                        group_id: None,
                    }],
                    tab_groups: Vec::new(),
                })
            },
            |_, _| unreachable!(),
        );
        assert_eq!(save_rep.status, 200, "workspace fixture save: {}", save_rep.body);

        let list_rep = handle_workspace_sessions_with(
            &prof_dir,
            &origin,
            true,
            &[],
            |_| unreachable!(),
            |_, _| unreachable!(),
        );
        assert_eq!(list_rep.status, 200);
        let list_json: serde_json::Value = serde_json::from_str(&list_rep.body).unwrap();
        assert_eq!(list_json["sessions"].as_array().unwrap().len(), 1);

        for bad_body in [
            br#"{"action":"save_current","name":"ok","extra":1}"#.as_slice(),
            br#"{"action":"restore","id":"ws_1","mode":"invalid"}"#.as_slice(),
            br#"{"action":"delete","id":"ws_1","force":true}"#.as_slice(),
        ] {
            let rep = handle_workspace_sessions_with(
                &prof_dir,
                &origin,
                false,
                bad_body,
                |_| unreachable!(),
                |_, _| unreachable!(),
            );
            assert_eq!(rep.status, 400);
        }

        let restore_rep = handle_workspace_sessions_with(
            &prof_dir,
            &origin,
            false,
            br#"{"action":"restore","id":"ws_1","mode":"append"}"#,
            |_| unreachable!(),
            |s, mode| {
                assert_eq!(s.id, "ws_1");
                assert_eq!(mode, "append");
                Ok(serde_json::json!({ "ok": true, "mode": mode, "restoredTabs": 1 }))
            },
        );
        assert_eq!(restore_rep.status, 200);

        let del_rep = handle_workspace_sessions_with(
            &prof_dir,
            &origin,
            false,
            br#"{"action":"delete","id":"ws_1"}"#,
            |_| unreachable!(),
            |_, _| unreachable!(),
        );
        assert_eq!(del_rep.status, 200);
        let _ = std::fs::remove_dir_all(&prof_dir);
    }

    #[test]
    fn research_compare_route_enforces_surface_and_otr_and_executes_preview_and_compare() {
        let origin = config::shell_origin();
        let sidepanel = restricted_page(&format!("{origin}/sidepanel.html?framed=1"), true);
        let conv = restricted_page(&format!("{origin}/conversation.html"), true);
        let settings = restricted_page(&format!("{origin}/settings.html"), true);

        let preview_req = serde_json::json!({
            "action": "preview",
            "sources": [
                {
                    "id": "tab-1",
                    "kind": "web_tab",
                    "title": "Latency Bench",
                    "url": "https://example.org/bench?token=secret",
                    "content_text": "Throughput improved 42% using event-driven IPC."
                },
                {
                    "id": "priv-1",
                    "kind": "web_tab",
                    "title": "Private",
                    "url": "https://example.org/private",
                    "content_text": "Hidden text",
                    "is_private": true
                }
            ]
        })
        .to_string();

        assert!(matches!(
            request(&origin, RESEARCH_COMPARE_PATH, sidepanel, &preview_req),
            Plan::ResearchCompare { .. }
        ));
        assert!(matches!(
            request(&origin, RESEARCH_COMPARE_PATH, conv, &preview_req),
            Plan::ResearchCompare { .. }
        ));
        // Wrong page / external origin / OTR / wrong method must all fail closed.
        assert!(matches!(
            request(&origin, RESEARCH_COMPARE_PATH, settings, &preview_req),
            Plan::Ready(r) if r.status == 403
        ));
        assert!(matches!(
            request("https://evil.example", RESEARCH_COMPARE_PATH, sidepanel, &preview_req),
            Plan::Ready(r) if r.status == 403
        ));
        let otr_plan = route(
            "POST",
            RESEARCH_COMPARE_PATH,
            "",
            RequestContext {
                initiator: &origin,
                without_frame: false,
                page: sidepanel,
                browser_id: Some(1),
                document_frame_id: None,
                is_off_the_record: true,
            },
            Ok(preview_req.as_bytes().to_vec()),
            None,
        );
        assert!(matches!(otr_plan, Plan::Ready(r) if r.status == 403));

        let pre_reply = handle_research_compare_host_request(0, preview_req.as_bytes());
        assert_eq!(pre_reply.status, 200);
        let pre_json: serde_json::Value = serde_json::from_str(&pre_reply.body).unwrap();
        assert_eq!(pre_json["ok"], true);
        assert_eq!(pre_json["preview"]["included_count"], 1);
        assert_eq!(pre_json["preview"]["excluded_count"], 1);

        let bad_reply = handle_research_compare_host_request(0, br#"{"action":"preview","sources":[],"extra":1}"#);
        assert_eq!(bad_reply.status, 400);

        let cmp_req = serde_json::json!({
            "action": "compare",
            "question": "Throughput?",
            "topics": ["Throughput"],
            "sources": [
                {
                    "id": "t1",
                    "kind": "web_tab",
                    "title": "Doc A",
                    "url": "https://a.example/spec",
                    "content_text": "Throughput: 1200 req/s in benchmark."
                },
                {
                    "id": "p1",
                    "kind": "pdf_document",
                    "title": "Doc B PDF",
                    "url": "https://b.example/paper.pdf",
                    "content_text": "Throughput: 900 req/s in benchmark."
                }
            ]
        })
        .to_string();
        let cmp_reply = handle_research_compare_host_request(0, cmp_req.as_bytes());
        assert_eq!(cmp_reply.status, 200);
        let cmp_json: serde_json::Value = serde_json::from_str(&cmp_reply.body).unwrap();
        assert_eq!(cmp_json["ok"], true);
        let rows = cmp_json["report"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["conflict"], true);
        assert_eq!(rows[0]["status"], "conflict");
    }

    #[test]
    fn audible_sync_and_selection_prompt_routes_enforce_caller_and_privacy_gates() {
        let origin = config::shell_origin();
        let sidepanel = restricted_page(&format!("{origin}/sidepanel.html?framed=1"), true);
        let conv = restricted_page(&format!("{origin}/conversation.html"), true);
        let settings = restricted_page(&format!("{origin}/settings.html"), true);

        // /v1/audible-sync: service worker only (`without_frame: true`, `browser_id: None`)
        let sw_plan = route(
            "POST",
            AUDIBLE_SYNC_PATH,
            "",
            RequestContext {
                initiator: &origin,
                without_frame: true,
                page: None,
                browser_id: None,
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(br#"{"urls":["https://media.example/video"]}"#.to_vec()),
            None,
        );
        assert!(matches!(sw_plan, Plan::AudibleSync(_)));
        let page_denied = route(
            "POST",
            AUDIBLE_SYNC_PATH,
            "",
            RequestContext {
                initiator: &origin,
                without_frame: false,
                page: sidepanel,
                browser_id: Some(10),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(br#"{"urls":[]}"#.to_vec()),
            None,
        );
        assert!(matches!(page_denied, Plan::Ready(r) if r.status == 403));

        let audible_ok = handle_audible_sync_host_request(
            br#"{"urls":["https://a.example/1","chrome://settings","javascript:alert(1)","https://b.example/2"]}"#,
        );
        assert_eq!(audible_ok.status, 200);
        let audible_json: serde_json::Value = serde_json::from_str(&audible_ok.body).unwrap();
        assert_eq!(audible_json["ok"], true);
        assert_eq!(audible_json["updated"], 2);
        assert_eq!(handle_audible_sync_host_request(br#"{"urls":[],"bad":1}"#).status, 400);

        // /v1/selection-prompt: non-OTR SidePanel / Conversation / MiniChat only
        for page in [sidepanel, conv] {
            let get_plan = route(
                "GET",
                SELECTION_PROMPT_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page,
                    browser_id: Some(21),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            );
            assert!(matches!(get_plan, Plan::SelectionPrompt { browser_id: 21, method_get: true, .. }));
        }
        assert!(matches!(
            route(
                "GET",
                SELECTION_PROMPT_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: settings,
                    browser_id: Some(21),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::Ready(r) if r.status == 403
        ));
        assert!(matches!(
            route(
                "POST",
                SELECTION_PROMPT_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: sidepanel,
                    browser_id: Some(21),
                    document_frame_id: None,
                    is_off_the_record: true,
                },
                Ok(br#"{"action":"consume","seq":1}"#.to_vec()),
                None,
            ),
            Plan::Ready(r) if r.status == 403
        ));

        let get_reply = handle_selection_prompt_host_request(21, true, b"");
        assert_eq!(get_reply.status, 200);
        let get_json: serde_json::Value = serde_json::from_str(&get_reply.body).unwrap();
        assert_eq!(get_json["ok"], true);
        assert!(get_json["pending"].is_null());
        assert_eq!(
            handle_selection_prompt_host_request(21, false, br#"{"action":"consume"}"#).status,
            400
        );
    }

    #[test]
    fn frame_wait_routes_long_poll_only_when_revision_matches_and_routed_notices_cap_at_64() {
        let origin = config::shell_origin();
        let frame_page = restricted_page(&format!("{origin}/frame-shell.html?pane=topbar"), true);
        let rev = crate::frame::current_revision();
        let wait_plan = route(
            "GET",
            FRAME_PATH,
            &format!("pane=topbar&since={rev}&wait_ms=2500"),
            RequestContext {
                initiator: &origin,
                without_frame: false,
                page: frame_page,
                browser_id: Some(77),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(
            wait_plan,
            Plan::FrameWait {
                browser_id: 77,
                since,
                wait_ms: 2500,
                ..
            } if since == rev
        ));

        let immediate_plan = route(
            "GET",
            FRAME_PATH,
            "pane=topbar&since=0",
            RequestContext {
                initiator: &origin,
                without_frame: false,
                page: frame_page,
                browser_id: Some(77),
                document_frame_id: None,
                is_off_the_record: false,
            },
            Ok(Vec::new()),
            None,
        );
        assert!(matches!(immediate_plan, Plan::Ready(r) if r.status == 200));

        // Ensure routed notice ring buffer caps at MAX_ROUTED_INBOUND_NOTICES (64) without panicking.
        for idx in 0..70u64 {
            push_routed_inbound_notice(RoutedInboundNotice {
                channel_id: "ch-1".to_string(),
                reply_id: format!("rep-{idx}"),
                project_id: None,
                session_id: Some("11111111-1111-4111-8111-111111111111".to_string()),
                routed_at_unix: 1_700_000_000 + idx,
            });
        }
        let snap = routed_inbound_notices_snapshot();
        assert!(snap.len() <= MAX_ROUTED_INBOUND_NOTICES);
        assert_eq!(snap[0]["reply_id"], "rep-69");
    }

    #[test]
    fn youtube_response_filter_state_handles_chunks_small_output_and_overflow() {
        let payload = serde_json::to_vec(&serde_json::json!({
            "videoDetails": { "videoId": "vid1", "title": "Watch" },
            "adPlacements": [{ "x": 1 }],
            "playerAds": [{ "y": 2 }]
        }))
        .unwrap();

        // Feed in 11-byte input chunks and drain in 7-byte output buffers.
        let mut state =
            YoutubeResponseFilterState::new(naru_browser::adblock::YoutubeFilterTarget::PlayerJson);
        let mut out_sink = Vec::new();
        for chunk in payload.chunks(11) {
            let mut read = 0usize;
            let mut written = 0usize;
            let mut out_buf = [0u8; 7];
            let status = state.step(
                Some(chunk),
                Some(&mut read),
                Some(&mut out_buf),
                Some(&mut written),
            );
            assert_eq!(status, ResponseFilterStatus::NEED_MORE_DATA);
            assert_eq!(read, chunk.len());
            assert_eq!(written, 0);
        }
        loop {
            let mut read = 99usize;
            let mut written = 0usize;
            let mut out_buf = [0u8; 7];
            let status = state.step(
                None,
                Some(&mut read),
                Some(&mut out_buf),
                Some(&mut written),
            );
            assert_eq!(read, 0);
            out_sink.extend_from_slice(&out_buf[..written]);
            if status == ResponseFilterStatus::DONE {
                break;
            }
            assert_eq!(status, ResponseFilterStatus::NEED_MORE_DATA);
        }
        let parsed: serde_json::Value = serde_json::from_slice(&out_sink).unwrap();
        assert!(parsed.get("adPlacements").is_none());
        assert!(parsed.get("playerAds").is_none());
        assert_eq!(parsed["videoDetails"]["videoId"], "vid1");

        // Overflow passthrough preserves every input byte when > MAX_YT_FILTER_BYTES.
        let mut over =
            YoutubeResponseFilterState::new(naru_browser::adblock::YoutubeFilterTarget::PlayerJson);
        let seed = vec![b'a'; MAX_YT_FILTER_BYTES - 10];
        let mut read = 0;
        let mut written = 0;
        let mut out_buf = [0u8; 32];
        assert_eq!(
            over.step(Some(&seed), Some(&mut read), Some(&mut out_buf), Some(&mut written)),
            ResponseFilterStatus::NEED_MORE_DATA
        );
        assert_eq!(read, seed.len());

        let extra = vec![b'b'; 20];
        let mut passthrough = Vec::new();
        let mut offset = 0usize;
        let mut eof_done = false;
        while !eof_done {
            let in_slice = if offset < extra.len() { Some(&extra[offset..]) } else { None };
            let mut r = 0;
            let mut w = 0;
            let mut buf = [0u8; 1024];
            let st = over.step(in_slice, Some(&mut r), Some(&mut buf), Some(&mut w));
            offset += r;
            passthrough.extend_from_slice(&buf[..w]);
            if st == ResponseFilterStatus::DONE {
                eof_done = true;
            }
        }
        assert_eq!(passthrough.len(), MAX_YT_FILTER_BYTES + 10);
        assert!(passthrough[..seed.len()].iter().all(|&b| b == b'a'));
        assert!(passthrough[seed.len()..].iter().all(|&b| b == b'b'));
    }

    #[test]
    fn memory_stats_requires_frame_chrome_or_settings_top_level_page() {
        let origin = config::shell_origin();
        let chrome_page = restricted_page(&format!("{origin}/frame-shell.html?pane=sidebar&win=1"), true);
        let settings_page = restricted_page(&format!("{origin}/settings.html"), true);
        let newtab_page = restricted_page(&format!("{origin}/newtab.html"), true);
        for allowed in [chrome_page, settings_page] {
            assert!(matches!(
                route(
                    "GET",
                    MEMORY_STATS_PATH,
                    "",
                    RequestContext {
                        initiator: &origin,
                        without_frame: false,
                        page: allowed,
                        browser_id: Some(7),
                        document_frame_id: None,
                        is_off_the_record: false,
                    },
                    Ok(Vec::new()),
                    None,
                ),
                Plan::MemoryStats { browser_id: 7, method_get: true, .. }
            ));
        }
        assert!(matches!(
            route(
                "POST",
                MEMORY_STATS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: chrome_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(br#"{"action":"update","max_awake_tabs":1}"#.to_vec()),
                None,
            ),
            Plan::MemoryStats { browser_id: 7, method_get: false, .. }
        ));
        for denied in [newtab_page, None] {
            assert!(matches!(
                route(
                    "GET",
                    MEMORY_STATS_PATH,
                    "",
                    RequestContext {
                        initiator: &origin,
                        without_frame: false,
                        page: denied,
                        browser_id: Some(7),
                        document_frame_id: None,
                        is_off_the_record: false,
                    },
                    Ok(Vec::new()),
                    None,
                ),
                Plan::Ready(reply) if reply.status == 403
            ));
        }
        assert!(matches!(
            route(
                "POST",
                MEMORY_STATS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: chrome_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: true,
                },
                Ok(br#"{"action":"update","max_awake_tabs":1}"#.to_vec()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 403
        ));
        assert!(matches!(
            route(
                "DELETE",
                MEMORY_STATS_PATH,
                "",
                RequestContext {
                    initiator: &origin,
                    without_frame: false,
                    page: chrome_page,
                    browser_id: Some(7),
                    document_frame_id: None,
                    is_off_the_record: false,
                },
                Ok(Vec::new()),
                None,
            ),
            Plan::Ready(reply) if reply.status == 405
        ));
    }
}
