//! Feature route handlers extracted from `crate::api` (shortcuts, reader mode,
//! research compare, audible sync, and selection prompt).

use super::{unix_ms, Reply};
use std::sync::Mutex;

pub(crate) static SHORTCUTS_LOCK: Mutex<()> = Mutex::new(());

fn shortcut_command_meta(
    cmd: naru_browser::shortcut_store::ShortcutCommand,
) -> (&'static str, &'static str) {
    use naru_browser::shortcut_store::ShortcutCommand;
    match cmd {
        ShortcutCommand::NewTab => ("new_tab", "새 탭"),
        ShortcutCommand::CloseTab => ("close_tab", "현재 탭 닫기"),
        ShortcutCommand::RestoreClosedTab => ("restore_closed_tab", "최근 닫은 탭 복원"),
        ShortcutCommand::FocusAddressBar => ("focus_address_bar", "주소 표시줄 포커스"),
        ShortcutCommand::ReloadPage => ("reload_page", "페이지 새로고침"),
        ShortcutCommand::NavigateBack => ("navigate_back", "뒤로 가기"),
        ShortcutCommand::NavigateForward => ("navigate_forward", "앞으로 가기"),
        ShortcutCommand::FindInPage => ("find_in_page", "페이지 내 찾기"),
        ShortcutCommand::FindNext => ("find_next", "다음 찾기"),
        ShortcutCommand::FindPrevious => ("find_previous", "이전 찾기"),
        ShortcutCommand::DismissOverlay => ("dismiss_overlay", "오버레이 닫기"),
        ShortcutCommand::ToggleSidePanel => ("toggle_side_panel", "옆 패널 열기/닫기"),
        ShortcutCommand::OpenDeviceSearch => ("open_device_search", "통합 명령 팔레트 / 검색"),
        ShortcutCommand::OpenMiniPopup => ("open_mini_popup", "작은 대화 창 열기"),
        ShortcutCommand::SwitchPreviousTab => ("switch_previous_tab", "직전 탭 전환"),
        ShortcutCommand::SwitchSplitPane => ("switch_split_pane", "분할 보기 창 바꾸기"),
        ShortcutCommand::OpenInPrivateWindow => ("open_in_private_window", "새 비공개 창"),
    }
}

fn parse_shortcut_command_id(raw: &str) -> Option<naru_browser::shortcut_store::ShortcutCommand> {
    use naru_browser::shortcut_store::ShortcutCommand;
    ShortcutCommand::ALL
        .iter()
        .copied()
        .find(|&cmd| shortcut_command_meta(cmd).0 == raw)
}

pub(super) fn chord_to_json(chord: Option<&naru_browser::shortcut_store::KeyChord>) -> serde_json::Value {
    match chord {
        Some(c) => serde_json::json!({
            "ctrl": c.modifiers.ctrl,
            "alt": c.modifiers.alt,
            "shift": c.modifiers.shift,
            "code": c.code,
        }),
        None => serde_json::Value::Null,
    }
}

pub(super) fn serialize_shortcuts_snapshot(
    bindings: &std::collections::BTreeMap<
        naru_browser::shortcut_store::ShortcutCommand,
        Option<naru_browser::shortcut_store::KeyChord>,
    >,
    corrupt_preserved: bool,
) -> serde_json::Value {
    use naru_browser::shortcut_store::{default_bindings, ShortcutCommand};
    let defaults = default_bindings();
    let mini_chord = bindings
        .get(&ShortcutCommand::OpenMiniPopup)
        .and_then(|c| c.as_ref());
    let global_hotkey_registered =
        mini_chord.is_some() && crate::shortcuts::global_binding().as_ref() == mini_chord;
    let list: Vec<serde_json::Value> = ShortcutCommand::ALL
        .iter()
        .map(|&cmd| {
            let (id, label) = shortcut_command_meta(cmd);
            let chord = bindings.get(&cmd).and_then(|c| c.as_ref());
            let default_chord = defaults.get(&cmd).and_then(|c| c.as_ref());
            serde_json::json!({
                "command": id,
                "label": label,
                "chord": chord_to_json(chord),
                "default_chord": chord_to_json(default_chord),
            })
        })
        .collect();
    serde_json::json!({
        "ok": true,
        "corrupt_preserved": corrupt_preserved,
        "global_hotkey_registered": global_hotkey_registered,
        "shortcuts": list,
    })
}

pub(super) fn frame_reserved_chords() -> Vec<(String, String, naru_browser::shortcut_store::KeyChord)> {
    use naru_browser::shortcut_store::{KeyChord, Modifiers};
    let mut out = vec![
        ("naru-frame".to_string(), "next_tab".to_string(), KeyChord::new(Modifiers::CTRL, "Tab")),
        ("naru-frame".to_string(), "prev_tab".to_string(), KeyChord::new(Modifiers::CTRL_SHIFT, "Tab")),
        ("naru-frame".to_string(), "command_bar".to_string(), KeyChord::new(Modifiers::CTRL, "KeyK")),
        ("naru-frame".to_string(), "reload_f5".to_string(), KeyChord::new(Modifiers::NONE, "F5")),
        ("naru-frame".to_string(), "toggle_sidebar".to_string(), KeyChord::new(Modifiers::CTRL, "KeyB")),
        ("naru-frame".to_string(), "toggle_sidebar_bs".to_string(), KeyChord::new(Modifiers::CTRL, "Backslash")),
        ("naru-frame".to_string(), "toggle_split".to_string(), KeyChord::new(Modifiers::CTRL_SHIFT, "KeyS")),
        ("naru-frame".to_string(), "fullscreen".to_string(), KeyChord::new(Modifiers::NONE, "F11")),
        ("naru-frame".to_string(), "new_window".to_string(), KeyChord::new(Modifiers::CTRL, "KeyN")),
        ("naru-frame".to_string(), "print".to_string(), KeyChord::new(Modifiers::CTRL, "KeyP")),
        ("naru-frame".to_string(), "zoom_in".to_string(), KeyChord::new(Modifiers::CTRL, "Equal")),
        ("naru-frame".to_string(), "zoom_in_num".to_string(), KeyChord::new(Modifiers::CTRL, "NumpadAdd")),
        ("naru-frame".to_string(), "zoom_out".to_string(), KeyChord::new(Modifiers::CTRL, "Minus")),
        ("naru-frame".to_string(), "zoom_out_num".to_string(), KeyChord::new(Modifiers::CTRL, "NumpadSubtract")),
        ("naru-frame".to_string(), "zoom_reset".to_string(), KeyChord::new(Modifiers::CTRL, "Digit0")),
        ("naru-frame".to_string(), "zoom_reset_num".to_string(), KeyChord::new(Modifiers::CTRL, "Numpad0")),
        ("naru-frame".to_string(), "devtools".to_string(), KeyChord::new(Modifiers::NONE, "F12")),
        ("naru-frame".to_string(), "devtools_inspect".to_string(), KeyChord::new(Modifiers::CTRL_SHIFT, "KeyI")),
        ("naru-frame".to_string(), "devtools_console".to_string(), KeyChord::new(Modifiers::CTRL_SHIFT, "KeyJ")),
        ("naru-frame".to_string(), "devtools_elements".to_string(), KeyChord::new(Modifiers::CTRL_SHIFT, "KeyC")),
    ];
    for digit in 1..=9u8 {
        out.push((
            "naru-frame".to_string(),
            format!("tab_{digit}"),
            KeyChord::new(Modifiers::CTRL, format!("Digit{digit}")),
        ));
    }
    out
}

fn normalize_extension_key_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 1 {
        let ch = trimmed.chars().next().unwrap_or('\0');
        if ch.is_ascii_alphabetic() {
            return format!("Key{}", ch.to_ascii_uppercase());
        }
        if ch.is_ascii_digit() {
            return format!("Digit{ch}");
        }
        return String::new();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "up" | "arrowup" => "ArrowUp".to_string(),
        "down" | "arrowdown" => "ArrowDown".to_string(),
        "left" | "arrowleft" => "ArrowLeft".to_string(),
        "right" | "arrowright" => "ArrowRight".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "insert" => "Insert".to_string(),
        "delete" => "Delete".to_string(),
        "space" => "Space".to_string(),
        "tab" => "Tab".to_string(),
        "enter" => "Enter".to_string(),
        "escape" | "esc" => "Escape".to_string(),
        lower if lower.starts_with('f') && lower[1..].bytes().all(|b| b.is_ascii_digit()) => {
            lower.to_ascii_uppercase()
        }
        _ => trimmed.to_string(),
    }
}

pub(crate) fn parse_extension_shortcut_chord(
    raw: &str,
) -> Option<naru_browser::shortcut_store::KeyChord> {
    use naru_browser::shortcut_store::{KeyChord, Modifiers};
    let mut mods = Modifiers::NONE;
    let mut key_code: Option<String> = None;
    for part in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" => mods.alt = true,
            "shift" => mods.shift = true,
            "command" | "macctrl" | "meta" | "super" => return None,
            _ => {
                if key_code.is_some() {
                    return None;
                }
                let normalized = normalize_extension_key_token(part);
                if normalized.is_empty() || crate::frame::key_chord_to_cef_vk(&normalized).is_none() {
                    return None;
                }
                key_code = Some(normalized);
            }
        }
    }
    key_code.map(|code| KeyChord::new(mods, code))
}

pub(crate) fn extension_reserved_chords_for_profile(
    target_cmd: naru_browser::shortcut_store::ShortcutCommand,
    profile_dir: Option<&std::path::Path>,
) -> Vec<(String, String, naru_browser::shortcut_store::KeyChord)> {
    use naru_browser::shortcut_store::{KeyChord, Modifiers, ShortcutCommand};
    let mut out = frame_reserved_chords();
    if target_cmd != ShortcutCommand::ToggleSidePanel {
        out.push((
            "naru-shell".to_string(),
            "_execute_action".to_string(),
            KeyChord::new(Modifiers::ALT_SHIFT, "KeyY"),
        ));
    }
    if target_cmd != ShortcutCommand::OpenDeviceSearch {
        out.push((
            "naru-shell".to_string(),
            "open-local-search".to_string(),
            KeyChord::new(Modifiers::ALT_SHIFT, "KeyF"),
        ));
    }
    if let Some(dir) = profile_dir {
        for (ext_id, cmd_name, chord_str) in
            naru_browser::browser_extensions::enabled_extension_shortcuts(dir)
        {
            if let Some(chord) = parse_extension_shortcut_chord(&chord_str) {
                out.push((ext_id, cmd_name, chord));
            }
        }
    }
    out
}

fn parse_chord_object(
    val: &serde_json::Value,
) -> Result<Option<naru_browser::shortcut_store::KeyChord>, &'static str> {
    use naru_browser::shortcut_store::{KeyChord, Modifiers};
    if val.is_null() {
        return Ok(None);
    }
    let obj = val.as_object().ok_or("chord는 객체 또는 null이어야 합니다.")?;
    let ctrl = obj.get("ctrl").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let alt = obj.get("alt").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let shift = obj.get("shift").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let raw_code = obj
        .get("code")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 32 && crate::frame::key_chord_to_cef_vk(s).is_some())
        .ok_or("지원되지 않는 키 코드입니다.")?;
    Ok(Some(KeyChord::new(Modifiers { ctrl, alt, shift }, raw_code)))
}

pub(super) fn parse_reader_mode_action(body: &[u8]) -> Result<&'static str, &'static str> {
    let parsed = serde_json::from_slice::<serde_json::Value>(body)
        .map_err(|_| "리더 모드 JSON을 읽을 수 없습니다.")?;
    let obj = parsed
        .as_object()
        .ok_or("요청 본문은 JSON 객체여야 합니다.")?;
    if obj.len() != 1 || !obj.contains_key("action") {
        return Err("리더 모드 요청에는 action 필드만 허용됩니다.");
    }
    match obj.get("action").and_then(serde_json::Value::as_str) {
        Some("enter") => Ok("enter"),
        Some("exit") => Ok("exit"),
        Some("current") => Ok("current"),
        _ => Err("지원되지 않는 리더 모드 동작입니다."),
    }
}

pub(super) fn handle_reader_mode_host_request(browser_id: i32, body: &[u8]) -> Reply {
    let action = match parse_reader_mode_action(body) {
        Ok(a) => a,
        Err(msg) => return Reply::refused(400, "Bad Request", msg),
    };
    let res = match action {
        "enter" => crate::frame::enter_reader_mode_for_caller(browser_id),
        "exit" => crate::frame::exit_reader_mode_for_caller(browser_id),
        "current" => crate::frame::current_reader_doc_for_caller(browser_id),
        _ => Err((400, "지원되지 않는 리더 모드 동작입니다.".to_string())),
    };
    match res {
        Ok(val) => Reply::new(200, "OK", val.to_string()),
        Err((code, msg)) => {
            let status_text = match code {
                403 => "Forbidden",
                404 => "Not Found",
                409 => "Conflict",
                422 => "Unprocessable Entity",
                500 => "Internal Server Error",
                503 => "Service Unavailable",
                504 => "Gateway Timeout",
                _ => "Bad Request",
            };
            Reply::refused(code, status_text, &msg)
        }
    }
}

pub(super) fn handle_research_compare_host_request(browser_id: i32, body: &[u8]) -> Reply {
    use naru_browser::research_compare::{build_preview, compare_sources, CompareSourceInput};

    if crate::tabs::is_known_off_the_record(browser_id) {
        return Reply::refused(
            403,
            "Forbidden",
            "비공개 창에서는 리서치 비교를 사용할 수 없습니다.",
        );
    }

    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "리서치 비교 요청 JSON 형식이 올바르지 않습니다.");
    };
    let Some(obj) = val.as_object() else {
        return Reply::refused(400, "Bad Request", "리서치 비교 요청은 JSON 객체여야 합니다.");
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "action" | "question" | "topics" | "sources") {
            return Reply::refused(400, "Bad Request", "리서치 비교 요청에 허용되지 않은 필드가 포함되어 있습니다.");
        }
    }
    let Some(action) = obj.get("action").and_then(serde_json::Value::as_str) else {
        return Reply::refused(400, "Bad Request", "리서치 비교 action 필드가 필요합니다.");
    };
    if action == "list_tabs" {
        return match crate::frame::list_non_private_web_tabs(browser_id) {
            Ok(tabs) => {
                let items: Vec<serde_json::Value> = tabs
                    .into_iter()
                    .map(|(id, title, url)| {
                        serde_json::json!({
                            "id": id,
                            "title": title,
                            "url": url,
                            "is_private": false,
                        })
                    })
                    .collect();
                Reply::new(
                    200,
                    "OK",
                    serde_json::json!({
                        "ok": true,
                        "tabs": items,
                    })
                    .to_string(),
                )
            }
            Err((code, msg)) => Reply::refused(code, "Forbidden", &msg),
        };
    }
    let question = match obj.get("question") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            if s.chars().count() > 512 {
                return Reply::refused(400, "Bad Request", "리서치 비교 질문은 512자 이하여야 합니다.");
            }
            Some(s.as_str())
        }
        Some(_) => {
            return Reply::refused(400, "Bad Request", "question 필드는 문자열이어야 합니다.");
        }
    };
    let topics: Vec<String> = match obj.get("topics") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(v) => match serde_json::from_value::<Vec<String>>(v.clone()) {
            Ok(list) => list,
            Err(_) => {
                return Reply::refused(400, "Bad Request", "topics 필드는 문자열 배열이어야 합니다.");
            }
        },
    };
    let Some(sources_val) = obj.get("sources") else {
        return Reply::refused(400, "Bad Request", "sources 배열이 필요합니다.");
    };
    let Ok(sources) = serde_json::from_value::<Vec<CompareSourceInput>>(sources_val.clone()) else {
        return Reply::refused(400, "Bad Request", "sources 항목 형식이 올바르지 않습니다.");
    };

    match action {
        "preview" => {
            let preview = build_preview(&sources);
            Reply::new(
                200,
                "OK",
                serde_json::json!({
                    "ok": true,
                    "preview": preview,
                })
                .to_string(),
            )
        }
        "compare" => {
            let report = compare_sources(&sources, &topics);
            Reply::new(
                200,
                "OK",
                serde_json::json!({
                    "ok": true,
                    "question": question,
                    "report": report,
                })
                .to_string(),
            )
        }
        _ => Reply::refused(400, "Bad Request", "지원되지 않는 리서치 비교 동작입니다."),
    }
}

pub(super) fn handle_audible_sync_host_request(body: &[u8]) -> Reply {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "오디오 상태 동기화 JSON 형식이 올바르지 않습니다.");
    };
    let Some(obj) = val.as_object() else {
        return Reply::refused(400, "Bad Request", "오디오 상태 동기화 요청은 JSON 객체여야 합니다.");
    };
    for key in obj.keys() {
        if key != "urls" {
            return Reply::refused(400, "Bad Request", "오디오 상태 동기화 요청에 허용되지 않은 필드가 포함되어 있습니다.");
        }
    }
    let Some(raw_urls) = obj.get("urls").and_then(serde_json::Value::as_array) else {
        return Reply::refused(400, "Bad Request", "urls 배열이 필요합니다.");
    };
    let mut urls = Vec::new();
    for item in raw_urls.iter().take(64) {
        let Some(s) = item.as_str() else {
            continue;
        };
        let trimmed = s.trim();
        if trimmed.len() <= 2048
            && !trimmed.chars().any(char::is_control)
            && (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        {
            urls.push(trimmed.to_owned());
        }
    }
    let count = urls.len();
    crate::frame::sync_audible_urls(urls);
    Reply::new(
        200,
        "OK",
        serde_json::json!({
            "ok": true,
            "updated": count,
        })
        .to_string(),
    )
}

pub(super) fn handle_selection_prompt_host_request(
    browser_id: i32,
    method_get: bool,
    body: &[u8],
) -> Reply {
    if crate::tabs::is_known_off_the_record(browser_id) {
        return Reply::refused(
            403,
            "Forbidden",
            "비공개 창에서는 선택 텍스트 AI 작업을 사용할 수 없습니다.",
        );
    }
    if method_get {
        let pending = crate::frame::peek_selection_prompt_for_caller(browser_id)
            .map(|p| p.to_json())
            .unwrap_or(serde_json::Value::Null);
        return Reply::new(
            200,
            "OK",
            serde_json::json!({
                "ok": true,
                "pending": pending,
            })
            .to_string(),
        );
    }

    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "선택 텍스트 프롬프트 요청 JSON 형식이 올바르지 않습니다.");
    };
    let Some(obj) = val.as_object() else {
        return Reply::refused(400, "Bad Request", "선택 텍스트 프롬프트 요청은 JSON 객체여야 합니다.");
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "action" | "seq") {
            return Reply::refused(400, "Bad Request", "선택 텍스트 프롬프트 요청에 허용되지 않은 필드가 포함되어 있습니다.");
        }
    }
    if obj.get("action").and_then(serde_json::Value::as_str) != Some("consume") {
        return Reply::refused(400, "Bad Request", "지원되지 않는 선택 텍스트 프롬프트 동작입니다.");
    }
    let Some(seq) = obj.get("seq").and_then(serde_json::Value::as_u64) else {
        return Reply::refused(400, "Bad Request", "seq 값이 필요합니다.");
    };
    let consumed = crate::frame::consume_selection_prompt_for_caller(browser_id, seq);
    Reply::new(
        200,
        "OK",
        serde_json::json!({
            "ok": true,
            "consumed": consumed,
        })
        .to_string(),
    )
}

fn set_binding(
    store: &mut naru_browser::shortcut_store::ShortcutStore,
    cmd: naru_browser::shortcut_store::ShortcutCommand,
    chord: Option<naru_browser::shortcut_store::KeyChord>,
    ext: &[(String,String,naru_browser::shortcut_store::KeyChord)],
) -> Result<(),naru_browser::shortcut_store::ShortcutError> {
    use naru_browser::shortcut_store::ShortcutCommand;
    // Caller already holds SHORTCUTS_LOCK; take PROFILE_CONTROLS_LOCK second in strict order.
    let _controls_guard = crate::frame::PROFILE_CONTROLS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cmd != ShortcutCommand::OpenMiniPopup || !crate::frame::profile_controls().mini_popup_enabled {
        return store.set_binding(cmd, chord, ext);
    }
    store.validate_binding(cmd, chord.as_ref(), ext)?;
    crate::shortcuts::change_hotkey(chord.as_ref(), || store.set_binding(cmd, chord.clone(), ext))
}

pub(super) fn handle_shortcuts_host_request(
    profile_dir: &std::path::Path,
    caller_browser_id: Option<i32>,
    method_get: bool,
    body: &[u8],
) -> Reply {
    use naru_browser::shortcut_store::{default_bindings, ShortcutError, ShortcutStore};

    let _guard = match SHORTCUTS_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let naru_dir = profile_dir.join("naru");

    if method_get {
        return match ShortcutStore::load(&naru_dir) {
            Ok(store) => Reply::new(
                200,
                "OK",
                serialize_shortcuts_snapshot(store.bindings(), false).to_string(),
            ),
            Err(ShortcutError::CorruptStorePreserved(_)) => Reply::new(
                200,
                "OK",
                serialize_shortcuts_snapshot(&default_bindings(), true).to_string(),
            ),
            Err(err) => Reply::refused(500, "Internal Server Error", &err.to_string()),
        };
    }

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Reply::refused(400, "Bad Request", "단축키 요청 JSON을 읽을 수 없습니다.");
    };
    let Some(obj) = parsed.as_object() else {
        return Reply::refused(400, "Bad Request", "요청 본문은 JSON 객체여야 합니다.");
    };
    let action = obj
        .get("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    if action == "recording" {
        let active = obj
            .get("active")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        crate::frame::set_shortcut_recording_for_browser(caller_browser_id, active);
        return Reply::new(
            200,
            "OK",
            serde_json::json!({ "ok": true, "recording": active }).to_string(),
        );
    }

    let (mut store, corrupt_preserved) = match ShortcutStore::load(&naru_dir) {
        Ok(s) => (s, false),
        Err(ShortcutError::CorruptStorePreserved(_)) if action == "reset_all" => {
            let corrupt_path = naru_dir.join("shortcuts.json");
            let secs = unix_ms() / 1000;
            let backup = naru_dir.join(format!("shortcuts.corrupt-{secs}.json"));
            let _ = std::fs::rename(&corrupt_path, &backup);
            let Ok(mut fresh) = ShortcutStore::load(&naru_dir) else {
                return Reply::refused(500, "Internal Server Error", "기본 단축키 저장소를 초기화하지 못했습니다.");
            };
            if let Err(err) = crate::shortcuts::change_hotkey(None, || fresh.reset_all()) {
                return Reply::refused(500, "Internal Server Error", &err.to_string());
            }
            crate::frame::reload_shortcuts();
            return Reply::new(
                200,
                "OK",
                serialize_shortcuts_snapshot(fresh.bindings(), false).to_string(),
            );
        }
        Err(ShortcutError::CorruptStorePreserved(_)) if action == "list" => {
            return Reply::new(
                200,
                "OK",
                serialize_shortcuts_snapshot(&default_bindings(), true).to_string(),
            );
        }
        Err(ShortcutError::CorruptStorePreserved(_)) => {
            return Reply::refused(
                409,
                "Conflict",
                "손상된 shortcuts.json 파일이 감지되었습니다. 먼저 '모두 기본값으로 복원'을 실행해 주세요.",
            );
        }
        Err(err) => return Reply::refused(500, "Internal Server Error", &err.to_string()),
    };

    match action {
        "list" => Reply::new(
            200,
            "OK",
            serialize_shortcuts_snapshot(store.bindings(), corrupt_preserved).to_string(),
        ),
        "reset_all" => {
            if let Err(err) = crate::shortcuts::change_hotkey(None, || store.reset_all()) {
                return Reply::refused(500, "Internal Server Error", &err.to_string());
            }
            crate::frame::reload_shortcuts();
            Reply::new(
                200,
                "OK",
                serialize_shortcuts_snapshot(store.bindings(), false).to_string(),
            )
        }
        "reset_one" => {
            let Some(cmd_raw) = obj.get("command").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "command 필드가 필요합니다.");
            };
            let Some(cmd) = parse_shortcut_command_id(cmd_raw) else {
                return Reply::refused(400, "Bad Request", "알 수 없는 단축키 명령입니다.");
            };
            let default_chord = default_bindings().get(&cmd).cloned().unwrap_or(None);
            let ext = extension_reserved_chords_for_profile(cmd, Some(profile_dir));
            match set_binding(&mut store, cmd, default_chord, &ext) {
                Ok(()) => {
                    crate::frame::reload_shortcuts();
                    Reply::new(
                        200,
                        "OK",
                        serialize_shortcuts_snapshot(store.bindings(), false).to_string(),
                    )
                }
                Err(
                    err @ (ShortcutError::GlobalHotkeyUnavailable | ShortcutError::ReservedSystemChord(_)
                    | ShortcutError::ConflictWithCommand { .. }
                    | ShortcutError::ConflictWithExtension { .. }),
                ) => Reply::refused(409, "Conflict", &err.to_string()),
                Err(err) => Reply::refused(500, "Internal Server Error", &err.to_string()),
            }
        }
        "set" => {
            let Some(cmd_raw) = obj.get("command").and_then(serde_json::Value::as_str) else {
                return Reply::refused(400, "Bad Request", "command 필드가 필요합니다.");
            };
            let Some(cmd) = parse_shortcut_command_id(cmd_raw) else {
                return Reply::refused(400, "Bad Request", "알 수 없는 단축키 명령입니다.");
            };
            let Some(chord_val) = obj.get("chord") else {
                return Reply::refused(400, "Bad Request", "chord 필드가 필요합니다.");
            };
            let chord = match parse_chord_object(chord_val) {
                Ok(c) => c,
                Err(msg) => return Reply::refused(400, "Bad Request", msg),
            };
            let ext = extension_reserved_chords_for_profile(cmd, Some(profile_dir));
            match set_binding(&mut store, cmd, chord, &ext) {
                Ok(()) => {
                    crate::frame::reload_shortcuts();
                    Reply::new(
                        200,
                        "OK",
                        serialize_shortcuts_snapshot(store.bindings(), false).to_string(),
                    )
                }
                Err(
                    err @ (ShortcutError::GlobalHotkeyUnavailable | ShortcutError::ReservedSystemChord(_)
                    | ShortcutError::ConflictWithCommand { .. }
                    | ShortcutError::ConflictWithExtension { .. }),
                ) => Reply::refused(409, "Conflict", &err.to_string()),
                Err(err) => Reply::refused(500, "Internal Server Error", &err.to_string()),
            }
        }
        _ => Reply::refused(400, "Bad Request", "지원되지 않는 단축키 요청입니다."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use naru_browser::shortcut_store::{KeyChord, Modifiers, ShortcutCommand, ShortcutStore};

    #[test]
    fn shortcuts_snapshot_reports_global_hotkey_registered_status() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir()
            .join(format!("naru-feature-shortcuts-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(tmp.join("naru")).unwrap();

        {
            let _shortcuts_guard = SHORTCUTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            crate::shortcuts::stop_hotkey();
        }

        // No chord bound -> global_hotkey_registered is false
        let initial = handle_shortcuts_host_request(&tmp, None, true, b"");
        assert_eq!(initial.status, 200);
        let initial_json: serde_json::Value = serde_json::from_str(&initial.body).unwrap();
        assert_eq!(initial_json["global_hotkey_registered"], false);

        {
            let _shortcuts_guard = SHORTCUTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // Stored chord without an active OS registration -> global_hotkey_registered is false
            let mut store = ShortcutStore::load(&tmp.join("naru")).unwrap();
            let custom = KeyChord {
                modifiers: Modifiers {
                    ctrl: true,
                    alt: true,
                    shift: true,
                },
                code: "F11".into(),
            };
            store
                .set_binding(ShortcutCommand::OpenMiniPopup, Some(custom), &[])
                .unwrap();
            let unregistered = serialize_shortcuts_snapshot(store.bindings(), false);
            assert_eq!(unregistered["global_hotkey_registered"], false);

            // Matching OS registration -> global_hotkey_registered is true
            let free = ["F12", "F11", "F10", "F9", "F8", "F7"]
                .into_iter()
                .map(|code| KeyChord {
                    modifiers: Modifiers {
                        ctrl: true,
                        shift: true,
                        alt: true,
                    },
                    code: code.into(),
                })
                .find(|chord| crate::shortcuts::change_hotkey(Some(chord), || Ok(())).is_ok())
                .expect("free hotkey");
            store
                .set_binding(ShortcutCommand::OpenMiniPopup, Some(free), &[])
                .unwrap();
            let registered = serialize_shortcuts_snapshot(store.bindings(), false);
            assert_eq!(registered["global_hotkey_registered"], true);

            crate::shortcuts::stop_hotkey();
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
