//! Tools exposed when a user configures Naru as an external stdio MCP server.

use super::{
    exec::{
        ExecArgs, ExecPermissionMode, ExecPromptSource, ExecStreamEvent, ExecTransport,
        ExecTransportError, NamedPipeExecTransport, DEFAULT_EXEC_TIMEOUT, MAX_EXEC_TIMEOUT_SECS,
    },
    launch_browser,
    mcp_stdio::{self, McpToolHandler, ToolCallContext},
    memory_cli, profile_file, remote_cli,
    repl::{
        MAX_REPL_EXEC_TIMEOUT, MAX_REPL_SCRIPT_BYTES, NamedPipeReplTransport,
        ReplSessionCoordinator, ReplTransport,
    },
    sessions, verify_single_link_regular_file, LaunchTarget,
};
use naru_browser::{
    agent_rt::runtime::MAX_MESSAGE_CHARS,
    channels::{self as naru_channels, ChannelsState},
    local_time::SystemZone,
    profile_family::{self, Family, DEFAULT_ID},
    routines::{self as naru_routines, Schedule},
    shell_core::DATA_DIR_NAME,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use uuid::{Uuid, Version};

const MAX_SESSIONS_LIST_LIMIT: usize = 100;
const DEFAULT_SESSIONS_LIST_LIMIT: usize = 50;
const MAX_SESSIONS_LIST_OFFSET: usize = 10_000;
const MAX_READONLY_STATUS_FILE_BYTES: usize = 256 * 1024;
const VAULT_LOCK_FILE: &str = "vault.lock.dpapi";
const VAULT_ORIGINS_FILE: &str = "vault.origins.json";
const VAULT_PASSKEYS_FILE: &str = "vault_passkeys.json";
const DEFAULT_AUTO_LOCK_IDLE_SECS: u64 = 1_800;
const MIN_AUTO_LOCK_IDLE_SECS: u64 = 300;
const MAX_AUTO_LOCK_IDLE_SECS: u64 = 3_600;

pub(super) fn tools() -> Value {
    let read_only = json!({"readOnlyHint": true, "openWorldHint": false});
    let stateful_isolated = json!({"readOnlyHint": false, "openWorldHint": false});
    json!([
        {
            "name": "browser_profiles",
            "description": "List the browser profiles in the configured Naru profile family. Use an ID from this list for memory_search, exec or repl. The current flag marks the default profile.",
            "inputSchema": {"type":"object","properties":{},"additionalProperties":false},
            "annotations": read_only
        },
        {
            "name": "memory_search",
            "description": "Search a Naru profile's saved memories, retained episodes and consolidated topics by meaning, using its local embedding model.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "query":{"type":"string","minLength":1,"maxLength":500},
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."},
                    "limit":{"type":"integer","minimum":1,"maximum":10,"default":10}
                },
                "required":["query"],"additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "projects_list",
            "description": "List saved projects in a Naru browser profile without launching the browser.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "sessions_list",
            "description": "List saved conversation sessions in a Naru browser profile with optional project, archive, and pagination filters, without launching the browser.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."},
                    "project_id":{"type":"string","description":"Canonical lowercase UUIDv4 of the project to filter by."},
                    "archived":{"type":"boolean","default":false},
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_SESSIONS_LIST_LIMIT,"default":DEFAULT_SESSIONS_LIST_LIMIT},
                    "offset":{"type":"integer","minimum":0,"maximum":MAX_SESSIONS_LIST_OFFSET,"default":0}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "routines_list",
            "description": "List summarized non-secret routine definitions in a Naru browser profile without launching the browser.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "channels_status",
            "description": "Inspect non-secret webhook, channel connector, and outbound reply counts in a Naru browser profile without launching the browser.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "vault_status",
            "description": "Inspect strictly read-only Vault enrollment, Windows Hello, bound-origin entry count (entry_count_scope: bound_origins_only without decrypting vault.dpapi), passkey catalog count, and auto-lock metadata without launching the browser or exposing any secrets.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "workspaces_list",
            "description": "List named workspace session summaries in a Naru browser profile without launching the browser or exposing full tab paths/queries.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "settings_summary",
            "description": "Read sanitized summary counts of search, adblock, tab-sleep, extension registry, and shortcuts without exposing local paths or templates.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "remote_devices_list",
            "description": "List saved local device service configuration and cached remote devices for a Naru browser profile without launching the browser or exposing tokens.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."}
                },
                "additionalProperties":false
            },
            "annotations": read_only
        },
        {
            "name": "exec",
            "description": "Run a standalone or resumed Naru agent turn over the DACL-protected profile pipe, streaming progress notifications when progressToken is supplied.",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "prompt":{"type":"string","minLength":1,"maxLength":MAX_MESSAGE_CHARS},
                    "session_id":{"type":"string","description":"Canonical lowercase UUIDv4 of an existing session to resume."},
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."},
                    "project_id":{"type":"string","description":"Canonical lowercase UUIDv4 of the project."},
                    "permission_mode":{"type":"string","enum":["read-only","guard"],"default":"read-only"},
                    "timeout_sec":{"type":"integer","minimum":1,"maximum":MAX_EXEC_TIMEOUT_SECS,"default":300}
                },
                "required":["prompt"],"additionalProperties":false
            },
            "annotations": stateful_isolated
        },
        {
            "name": "repl",
            "description": "Evaluate JavaScript inside Naru's 5-layer isolated RequestContext (max 120s; switching profile_id immediately destroys the previous context).",
            "inputSchema": {
                "type":"object",
                "properties":{
                    "script":{"type":"string","minLength":1,"maxLength":MAX_REPL_SCRIPT_BYTES},
                    "profile_id":{"type":"string","description":"ID from browser_profiles. Defaults to the configured profile."},
                    "binding_id":{"type":"string","description":"Optional persistent REPL binding identifier."},
                    "reset":{"type":"boolean","default":false},
                    "timeout_sec":{"type":"integer","minimum":1,"maximum":120,"default":30}
                },
                "required":["script"],"additionalProperties":false
            },
            "annotations": stateful_isolated
        }
    ])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecInput {
    prompt: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    timeout_sec: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplInput {
    script: String,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    binding_id: Option<String>,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    timeout_sec: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileOnlyInput {
    #[serde(default)]
    profile_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsListInput {
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Serialize)]
struct RoutineSummaryDto {
    id: String,
    name: String,
    paused: bool,
    schedule_kind: &'static str,
    tool_mode: naru_routines::ToolMode,
    permission_mode: naru_browser::agent_rt::PermissionMode,
    project_id: Option<String>,
}

fn schedule_kind(schedule: &Schedule) -> &'static str {
    match schedule {
        Schedule::Once { .. } => "once",
        Schedule::Interval { .. } => "interval",
        Schedule::Daily { .. } => "daily",
        Schedule::Weekly { .. } => "weekly",
        Schedule::Monthly { .. } => "monthly",
        Schedule::Custom { .. } => "custom",
    }
}

fn validate_optional_profile_id(profile_id: Option<&str>) -> Result<(), String> {
    if let Some(prof) = profile_id {
        if prof != DEFAULT_ID && !profile_family::valid_id(prof) {
            return Err("profile_id가 올바르지 않습니다.".into());
        }
    }
    Ok(())
}

fn default_limit() -> usize {
    10
}

fn valid_uuid_v4(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random) && uuid.hyphenated().to_string() == id
    })
}

fn reject_null_fields(args: &Map<String, Value>, fields: &[&str]) -> Result<(), String> {
    for &field in fields {
        if args.get(field) == Some(&Value::Null) {
            return Err(format!("{field} 인수에는 null을 전달할 수 없습니다."));
        }
    }
    Ok(())
}

fn read_safe_profile_bytes(
    profile: &Path,
    file_name: &str,
    subject: &str,
) -> Result<Option<Vec<u8>>, String> {
    let Some((file, path)) = profile_file::open(profile, &[DATA_DIR_NAME], file_name, subject)?
    else {
        return Ok(None);
    };
    verify_single_link_regular_file(&file, subject, &path)?;
    let mut bytes = Vec::new();
    file.take((MAX_READONLY_STATUS_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error(subject, &path, err))?;
    if bytes.len() > MAX_READONLY_STATUS_FILE_BYTES {
        return Err(format!(
            "{subject} 크기가 허용 상한({MAX_READONLY_STATUS_FILE_BYTES}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    Ok(Some(bytes))
}

#[cfg(windows)]
fn dpapi_unprotect_envelope_value(encrypted: &[u8]) -> Result<Value, String> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let cb_data = u32::try_from(encrypted.len())
        .map_err(|_| "Vault 잠금 파일 크기가 허용 범위를 초과했습니다.".to_owned())?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: encrypted.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points to `encrypted` for the duration of `CryptUnprotectData`.
    let mut plain = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|_| "Vault 잠금 봉투를 읽지 못했습니다.".to_owned())?;
        let copied = if output.cbData == 0 || output.pbData.is_null() {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let vec = slice.to_vec();
            naru_channels::volatile_zeroize(slice);
            vec
        };
        if !output.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
        copied
    };
    let parsed = serde_json::from_slice::<Value>(&plain)
        .map_err(|_| "Vault 잠금 봉투 형식이 손상되었습니다.".to_owned());
    naru_channels::volatile_zeroize(&mut plain);
    parsed
}

fn read_vault_envelope_value(profile: &Path) -> Result<Option<Value>, String> {
    let Some(mut bytes) = read_safe_profile_bytes(profile, VAULT_LOCK_FILE, "Vault 잠금 파일")?
    else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let first_non_ws = bytes
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace());
    if first_non_ws == Some(b'{') {
        let parsed = serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| "Vault 잠금 봉투 형식이 손상되었습니다.".to_owned());
        naru_channels::volatile_zeroize(&mut bytes);
        return parsed.map(Some);
    }
    #[cfg(windows)]
    {
        let parsed = dpapi_unprotect_envelope_value(&bytes);
        naru_channels::volatile_zeroize(&mut bytes);
        parsed.map(Some)
    }
    #[cfg(not(windows))]
    {
        naru_channels::volatile_zeroize(&mut bytes);
        Ok(None)
    }
}

struct NaruMcpHandler {
    base_profile: PathBuf,
    family: Family,
    use_family_default: bool,
    repl_coordinator: ReplSessionCoordinator,
}

impl NaruMcpHandler {
    fn new(base_profile: &Path, use_family_default: bool) -> Result<Self, String> {
        naru_browser::agent_rt::paths::verify_no_reparse_chain(base_profile)
            .map_err(|err| err.to_string())?;
        if use_family_default {
            super::check_not_family_metadata_dir(base_profile)?;
        }
        let mut family = Family::of(base_profile)?;
        let mut resolved_base = base_profile.to_path_buf();
        if use_family_default {
            let (_, default_dir) = family.member_for_read(Some(DEFAULT_ID))?;
            naru_browser::agent_rt::paths::verify_no_reparse_chain(&default_dir)
                .map_err(|err| err.to_string())?;
            family = Family::of(&default_dir)?;
            resolved_base = default_dir;
        }
        Ok(Self {
            base_profile: resolved_base,
            use_family_default,
            family,
            repl_coordinator: ReplSessionCoordinator::default(),
        })
    }

    fn check_enabled(&self) -> Result<(), String> {
        if self.family.developer_settings()?.external_mcp_enabled {
            Ok(())
        } else {
            Err("이 프로필 모음에서 외부 MCP 서버가 꺼져 있습니다.".into())
        }
    }

    fn member(&self, id: Option<&str>) -> Result<(String, PathBuf), String> {
        profile_file::select_member(&self.family, id, self.use_family_default)
    }

    fn execute_projects_list(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| "projects_list의 profile_id 인수를 확인하세요.".to_owned())?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;
        let projects = sessions::list_projects(&target_profile)?;
        Ok(json!({
            "ok": true,
            "profile_id": resolved_id,
            "projects": projects,
            "total": projects.len(),
        }))
    }

    fn execute_sessions_list(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(
            args,
            &["profile_id", "project_id", "archived", "limit", "offset"],
        )?;
        let input: SessionsListInput =
            serde_json::from_value(Value::Object(args.clone())).map_err(|_| {
                "sessions_list의 profile_id, project_id, archived, limit, offset 인수를 확인하세요."
                    .to_owned()
            })?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        if let Some(pid) = &input.project_id {
            if !valid_uuid_v4(pid) {
                return Err("project_id는 소문자 UUIDv4 형식이어야 합니다.".into());
            }
        }
        let limit = match input.limit {
            None => DEFAULT_SESSIONS_LIST_LIMIT,
            Some(n) if (1..=MAX_SESSIONS_LIST_LIMIT).contains(&n) => n,
            Some(_) => return Err("sessions_list limit는 1~100 범위여야 합니다.".into()),
        };
        let offset = match input.offset {
            None => 0,
            Some(n) if n <= MAX_SESSIONS_LIST_OFFSET => n,
            Some(_) => return Err("sessions_list offset은 0~10000 범위여야 합니다.".into()),
        };
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;
        let mut reply = sessions::list(
            &target_profile,
            input.project_id.as_deref(),
            input.archived,
            limit,
            offset,
        )?;
        if let Some(obj) = reply.as_object_mut() {
            obj.insert("profile_id".to_owned(), json!(resolved_id));
        }
        Ok(reply)
    }

    fn execute_routines_list(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| "routines_list의 profile_id 인수를 확인하세요.".to_owned())?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;
        let zone = SystemZone::current();
        let saved = match profile_file::open(
            &target_profile,
            &[DATA_DIR_NAME, naru_routines::DIRECTORY_NAME],
            naru_routines::FILE_NAME,
            "루틴 파일",
        )? {
            Some((file, path)) => {
                verify_single_link_regular_file(&file, "루틴 파일", &path)?;
                naru_routines::read_saved(file, &zone)
                    .map_err(|error| format!("{error} ({})", path.display()))?
            }
            None => naru_routines::SavedRoutines::default(),
        };
        let items: Vec<RoutineSummaryDto> = saved
            .routines
            .iter()
            .map(|entry| {
                let r = &entry.definition;
                RoutineSummaryDto {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    paused: r.paused,
                    schedule_kind: schedule_kind(&r.schedule),
                    tool_mode: r.tool_mode,
                    permission_mode: r.permission_mode,
                    project_id: r.project_id.clone(),
                }
            })
            .collect();
        Ok(json!({
            "ok": true,
            "profile_id": resolved_id,
            "routines": items,
            "total": items.len(),
        }))
    }

    fn execute_channels_status(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| "channels_status의 profile_id 인수를 확인하세요.".to_owned())?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;

        let state = match read_safe_profile_bytes(
            &target_profile,
            naru_channels::CHANNELS_FILE,
            "채널 설정 파일",
        )? {
            Some(bytes) => {
                let parsed: ChannelsState = serde_json::from_slice(&bytes)
                    .map_err(|_| "채널 설정 파일 형식이 손상되었습니다.".to_owned())?;
                if parsed.version != naru_channels::CHANNELS_SCHEMA_VERSION {
                    return Err("지원하지 않는 채널 설정 버전입니다.".into());
                }
                parsed
            }
            None => ChannelsState::default(),
        };

        let webhook_count = state.webhooks.len();
        let enabled_webhook_count = state.webhooks.iter().filter(|w| w.enabled).count();
        let channel_count = state.channels.len();
        let enabled_channel_count = state.channels.iter().filter(|c| c.enabled).count();
        let pending_reply_count = state
            .pending_replies
            .iter()
            .filter(|r| r.dispatched_at_unix.is_none())
            .count();
        let approved_reply_count = state
            .pending_replies
            .iter()
            .filter(|r| r.approved_at_unix.is_some() && r.dispatched_at_unix.is_none())
            .count();
        let in_flight_reply_count = state
            .pending_replies
            .iter()
            .filter(|r| r.in_flight_since_unix.is_some() && r.dispatched_at_unix.is_none())
            .count();
        let seen_delivery_count = state.seen_deliveries.len();

        Ok(json!({
            "ok": true,
            "profile_id": resolved_id,
            "webhook_count": webhook_count,
            "enabled_webhook_count": enabled_webhook_count,
            "channel_count": channel_count,
            "enabled_channel_count": enabled_channel_count,
            "pending_reply_count": pending_reply_count,
            "approved_reply_count": approved_reply_count,
            "in_flight_reply_count": in_flight_reply_count,
            "seen_delivery_count": seen_delivery_count,
        }))
    }

    fn execute_vault_status(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| "vault_status의 profile_id 인수를 확인하세요.".to_owned())?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;

        // Amendment #3: strictly read into `serde_json::Value` (never strict `VaultKeyEnvelope`).
        let envelope_val = read_vault_envelope_value(&target_profile)?;
        let (
            initialized,
            has_master_password,
            has_windows_hello,
            has_recovery_key,
            auto_lock_idle_secs,
        ) = match envelope_val.as_ref().and_then(Value::as_object) {
            Some(obj) => {
                let has_master = obj
                    .get("master_slot")
                    .and_then(Value::as_object)
                    .and_then(|s| s.get("ciphertext_b64"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                let has_hello = obj.get("hello_slot").is_some_and(Value::is_object);
                let has_recovery = obj
                    .get("recovery_slot")
                    .and_then(Value::as_object)
                    .and_then(|s| s.get("ciphertext_b64"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                let idle_secs = obj
                    .get("auto_lock_idle_secs")
                    .and_then(Value::as_u64)
                    .filter(|secs| (MIN_AUTO_LOCK_IDLE_SECS..=MAX_AUTO_LOCK_IDLE_SECS).contains(secs))
                    .unwrap_or(DEFAULT_AUTO_LOCK_IDLE_SECS);
                (true, has_master, has_hello, has_recovery, idle_secs)
            }
            None => (false, false, false, false, DEFAULT_AUTO_LOCK_IDLE_SECS),
        };
        drop(envelope_val);

        let entry_count = match read_safe_profile_bytes(
            &target_profile,
            VAULT_ORIGINS_FILE,
            "Vault 오리진 파일",
        )? {
            Some(bytes) => serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|val| val.get("bindings").and_then(Value::as_object).map(Map::len))
                .unwrap_or(0),
            None => 0,
        };

        let passkey_count = match read_safe_profile_bytes(
            &target_profile,
            VAULT_PASSKEYS_FILE,
            "Vault 패스키 카탈로그 파일",
        )? {
            Some(bytes) => {
                let parsed: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| "Vault 패스키 카탈로그 파일 형식이 손상되었습니다.".to_owned())?;
                parsed
                    .get("entries")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            }
            None => 0,
        };

        let vault_file_present = match profile_file::open(
            &target_profile,
            &[DATA_DIR_NAME],
            "vault.dpapi",
            "Vault 파일",
        )? {
            Some((file, path)) => {
                verify_single_link_regular_file(&file, "Vault 파일", &path)?;
                true
            }
            None => false,
        };

        Ok(json!({
            "ok": true,
            "profile_id": resolved_id,
            "initialized": initialized,
            "vault_file_present": vault_file_present,
            "has_master_password": has_master_password,
            "has_windows_hello": has_windows_hello,
            "has_recovery_key": has_recovery_key,
            "entry_count": entry_count,
            "bound_origin_count": entry_count,
            "entry_count_scope": "bound_origins_only",
            "passkey_count": passkey_count,
            "auto_lock_idle_secs": auto_lock_idle_secs,
        }))
    }

    fn execute_profile_scoped_dto(
        &self,
        tool_name: &str,
        args: &Map<String, Value>,
        loader: fn(&Path) -> Result<Value, String>,
    ) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| format!("{tool_name}의 profile_id 인수를 확인하세요."))?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;
        let mut reply = loader(&target_profile)?;
        if let Some(obj) = reply.as_object_mut() {
            obj.insert("profile_id".to_owned(), json!(resolved_id));
        }
        Ok(reply)
    }

    fn execute_workspaces_list(&self, args: &Map<String, Value>) -> Result<Value, String> {
        self.execute_profile_scoped_dto("workspaces_list", args, super::workspaces_cli::list_dto)
    }

    fn execute_settings_summary(&self, args: &Map<String, Value>) -> Result<Value, String> {
        self.execute_profile_scoped_dto("settings_summary", args, super::settings_cli::summary_dto)
    }

    fn execute_remote_devices_list(&self, args: &Map<String, Value>) -> Result<Value, String> {
        reject_null_fields(args, &["profile_id"])?;
        let input: ProfileOnlyInput = serde_json::from_value(Value::Object(args.clone()))
            .map_err(|_| "remote_devices_list의 profile_id 인수를 확인하세요.".to_owned())?;
        validate_optional_profile_id(input.profile_id.as_deref())?;
        let (resolved_id, target_profile) =
            self.member(input.profile_id.as_deref())?;

        let snap = remote_cli::load_local_remote_snapshot(&target_profile)?;
        Ok(json!({
            "ok": true,
            "profile_id": resolved_id,
            "configured": snap.configured,
            "endpoint_origin": snap.endpoint_origin,
            "account_id": snap.account_id,
            "device_id": snap.device_id,
            "devices": snap.devices,
        }))
    }

    fn execute_exec<W: Write>(
        &self,
        args: &Map<String, Value>,
        ctx: &ToolCallContext<'_, W>,
    ) -> Result<Value, String> {
        reject_null_fields(
            args,
            &[
                "session_id",
                "profile_id",
                "project_id",
                "permission_mode",
                "timeout_sec",
            ],
        )?;
        let input: ExecInput = serde_json::from_value(Value::Object(args.clone())).map_err(|_| {
            "exec의 prompt, session_id, profile_id, project_id, permission_mode, timeout_sec 인수를 확인하세요."
                .to_owned()
        })?;
        let trimmed = input.prompt.trim();
        if trimmed.is_empty()
            || input
                .prompt
                .chars()
                .take(MAX_MESSAGE_CHARS + 1)
                .count()
                > MAX_MESSAGE_CHARS
        {
            return Err("exec 프롬프트가 비어 있거나 길이 상한을 초과했습니다.".into());
        }
        if let Some(sid) = &input.session_id {
            if !valid_uuid_v4(sid) {
                return Err("session_id는 소문자 UUIDv4 형식이어야 합니다.".into());
            }
        }
        if let Some(pid) = &input.project_id {
            if !valid_uuid_v4(pid) {
                return Err("project_id는 소문자 UUIDv4 형식이어야 합니다.".into());
            }
        }
        if let Some(prof) = &input.profile_id {
            if prof != DEFAULT_ID && !profile_family::valid_id(prof) {
                return Err("profile_id가 올바르지 않습니다.".into());
            }
        }
        let permission_mode = match input.permission_mode.as_deref() {
            None => ExecPermissionMode::ReadOnly,
            Some(raw) => ExecPermissionMode::parse(raw)
                .ok_or_else(|| "exec permission_mode는 read-only 또는 guard만 허용됩니다.".to_owned())?,
        };
        let timeout = match input.timeout_sec {
            None => DEFAULT_EXEC_TIMEOUT,
            Some(secs) if (1..=MAX_EXEC_TIMEOUT_SECS).contains(&secs) => Duration::from_secs(secs),
            Some(_) => return Err("exec timeout_sec은 1~3600초 범위여야 합니다.".into()),
        };

        let (_, target_folder) = self.member(input.profile_id.as_deref())?;
        let exec_args = ExecArgs {
            profile_id: input.profile_id,
            session_id: input.session_id,
            project_id: input.project_id,
            provider: None,
            model: None,
            prompt: ExecPromptSource::Inline(trimmed.to_owned()),
            permission_mode,
            timeout,
            stream_jsonl: true,
        };
        let mut transport = NamedPipeExecTransport::with_source(&target_folder, None, naru_browser::ai_workspace::ExecSource::Mcp, |dir| {
            launch_browser(dir, LaunchTarget::ProfileControl)
        })?;

        run_mcp_exec(&exec_args, trimmed, &mut transport, ctx)
    }

    fn execute_repl<W: Write>(
        &mut self,
        args: &Map<String, Value>,
        ctx: &ToolCallContext<'_, W>,
    ) -> Result<Value, String> {
        if ctx.cancelled.load(Ordering::Acquire) {
            return Err("notifications/cancelled 요청으로 실행을 취소했습니다.".into());
        }
        reject_null_fields(args, &["profile_id", "binding_id", "timeout_sec"])?;
        let input: ReplInput = serde_json::from_value(Value::Object(args.clone())).map_err(|_| {
            "repl의 script, profile_id, binding_id, reset, timeout_sec 인수를 확인하세요.".to_owned()
        })?;
        if input.script.trim().is_empty()
            || input.script.len() > MAX_REPL_SCRIPT_BYTES
            || input.script.contains('\0')
        {
            return Err("repl script가 비어 있거나 256KiB 상한을 초과했습니다.".into());
        }
        let timeout_sec = match input.timeout_sec {
            None => 30,
            Some(s) if (1..=MAX_REPL_EXEC_TIMEOUT.as_secs()).contains(&s) => s,
            Some(_) => return Err("repl timeout_sec은 1~120초 범위여야 합니다.".into()),
        };
        if let Some(binding) = &input.binding_id {
            if binding.is_empty()
                || binding.len() > 128
                || !binding
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err("binding_id 형식이 올바르지 않습니다.".into());
            }
        }
        let (resolved_profile_id, _) = self.member(input.profile_id.as_deref())?;
        let mut transport = NamedPipeReplTransport::with_cancel_flag(
            self.base_profile.clone(),
            &ctx.cancelled,
            |dir| launch_browser(dir, LaunchTarget::ProfileControl),
        );

        let outcome = self.repl_coordinator.eval_with_binding(
            &mut transport,
            Some(resolved_profile_id.as_str()),
            input.binding_id.as_deref(),
            &input.script,
            timeout_sec * 1_000,
            input.reset,
        )?;
        if !outcome.ok {
            let reason = outcome
                .error
                .unwrap_or_else(|| "격리 REPL 실행에 실패했습니다.".into());
            return Err(reason);
        }
        serde_json::to_value(outcome).map_err(|_| "REPL 결과를 직렬화할 수 없습니다.".into())
    }
}

impl Drop for NaruMcpHandler {
    fn drop(&mut self) {
        if let Some((prof_opt, binding)) = self.repl_coordinator.active_session() {
            let prof_owned = prof_opt.map(str::to_owned);
            let binding_owned = binding.to_owned();
            let mut transport = NamedPipeReplTransport::new(self.base_profile.clone(), |_| {
                Err("종료 중에는 브라우저를 새로 기동하지 않습니다.".into())
            });
            let _ = transport.reset(prof_owned.as_deref(), Some(&binding_owned));
        }
    }
}

const MAX_COLLECTED_DELTA_BYTES: usize = 8 * 1024 * 1024;

pub(super) fn run_mcp_exec<W: Write>(
    exec_args: &ExecArgs,
    prompt: &str,
    transport: &mut impl ExecTransport,
    ctx: &ToolCallContext<'_, W>,
) -> Result<Value, String> {
    if ctx.cancelled.load(Ordering::Acquire) {
        return Err("요청이 시작 전에 취소되었습니다.".into());
    }
    let deadline = Instant::now() + exec_args.timeout;
    let handle = transport
        .start_or_resume(exec_args, prompt, deadline, &ctx.cancelled)
        .map_err(|err| match err {
            ExecTransportError::Timeout => "제한 시간 안에 exec 실행이 시작되지 않았습니다.".to_owned(),
            ExecTransportError::Cancelled => {
                "notifications/cancelled 요청으로 실행을 취소했습니다.".to_owned()
            }
            ExecTransportError::Disconnected(msg) | ExecTransportError::Protocol(msg) => msg,
        })?;
    let mut progress_seq = 0u64;
    if let Some(token) = ctx.progress_token {
        progress_seq += 1;
        let _ = ctx.writer.send_progress(
            token,
            progress_seq,
            None,
            &format!("session_bound:{}", handle.session_id),
        );
    }

    let mut collected_deltas = String::new();

    loop {
        if ctx.cancelled.load(Ordering::Acquire) {
            let _ = transport.cancel(&handle);
            return Err("notifications/cancelled 요청으로 실행을 취소했습니다.".into());
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = transport.cancel(&handle);
            return Err("제한 시간 안에 exec 실행이 완료되지 않았습니다.".into());
        }
        let step_deadline = deadline.min(now + Duration::from_millis(50));
        match transport.next_event(&handle, step_deadline, &ctx.cancelled) {
            Ok(Some(event)) => match event {
                ExecStreamEvent::SessionBound { .. } => {}
                ExecStreamEvent::Delta { text, .. } => {
                    if collected_deltas.len() < MAX_COLLECTED_DELTA_BYTES {
                        let remaining = MAX_COLLECTED_DELTA_BYTES - collected_deltas.len();
                        if text.len() <= remaining {
                            collected_deltas.push_str(&text);
                        } else {
                            let mut cut = remaining;
                            while cut > 0 && !text.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            collected_deltas.push_str(&text[..cut]);
                        }
                    }
                    if let Some(token) = ctx.progress_token {
                        progress_seq += 1;
                        let _ = ctx.writer.send_progress(token, progress_seq, None, &text);
                    }
                }
                ExecStreamEvent::ToolStatus { tool, status, .. } => {
                    if let Some(token) = ctx.progress_token {
                        progress_seq += 1;
                        let _ = ctx.writer.send_progress(
                            token,
                            progress_seq,
                            None,
                            &format!("tool:{tool}:{status}"),
                        );
                    }
                }
                ExecStreamEvent::ApprovalWaiting { summary, .. } => {
                    if let Some(token) = ctx.progress_token {
                        progress_seq += 1;
                        let _ = ctx.writer.send_progress(
                            token,
                            progress_seq,
                            None,
                            &format!("approval_waiting:{summary}"),
                        );
                    }
                }
                ExecStreamEvent::Completed {
                    session_id,
                    answer,
                    usage,
                } => {
                    let final_answer = if answer.is_empty() {
                        collected_deltas
                    } else {
                        answer
                    };
                    return Ok(json!({
                        "ok": true,
                        "request_id": ctx.request_id,
                        "session_id": session_id,
                        "turn_id": handle.turn_id,
                        "resumed": handle.resumed,
                        "answer": final_answer,
                        "usage": usage,
                    }));
                }
                ExecStreamEvent::Failed { code, message } => {
                    return Err(format!("{code}: {message}"));
                }
            },
            Ok(None) => {
                return Err("완료 응답 없이 실행 스트림이 닫혔습니다.".into());
            }
            Err(ExecTransportError::Cancelled) => {
                let _ = transport.cancel(&handle);
                return Err("notifications/cancelled 요청으로 실행을 취소했습니다.".into());
            }
            Err(ExecTransportError::Timeout) => {
                if Instant::now() >= deadline {
                    let _ = transport.cancel(&handle);
                    return Err("제한 시간 안에 exec 실행이 완료되지 않았습니다.".into());
                }
            }
            Err(ExecTransportError::Disconnected(msg) | ExecTransportError::Protocol(msg)) => {
                return Err(msg);
            }
        }
    }
}

impl<W: Write> McpToolHandler<W> for NaruMcpHandler {
    fn authorize_tools(&self) -> Result<(), String> {
        self.check_enabled()
    }

    fn tools(&self) -> Value {
        tools()
    }

    fn call(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        ctx: &ToolCallContext<'_, W>,
    ) -> Result<Value, String> {
        match name {
            "browser_profiles" if args.is_empty() => {
                Ok(json!({"profiles": self.family.listed_profiles()?}))
            }
            "browser_profiles" => Err("browser_profiles에는 인수가 필요하지 않습니다.".into()),
            "memory_search" => {
                if args.get("profile_id") == Some(&Value::Null) {
                    return Err("profile_id에는 프로필 ID를 입력하세요.".into());
                }
                let search: Search = serde_json::from_value(Value::Object(args.clone()))
                    .map_err(|_| "memory_search의 query, profile_id, limit 인수를 확인하세요.")?;
                let (id, folder) = self.member(search.profile_id.as_deref())?;
                memory_cli::search(&folder, &id, &search.query, search.limit)
            }
            "projects_list" => self.execute_projects_list(args),
            "sessions_list" => self.execute_sessions_list(args),
            "routines_list" => self.execute_routines_list(args),
            "channels_status" => self.execute_channels_status(args),
            "vault_status" => self.execute_vault_status(args),
            "workspaces_list" => self.execute_workspaces_list(args),
            "settings_summary" => self.execute_settings_summary(args),
            "remote_devices_list" => self.execute_remote_devices_list(args),
            "exec" => self.execute_exec(args, ctx),
            "repl" => self.execute_repl(args, ctx),
            _ => Err("알 수 없는 도구입니다.".into()),
        }
    }
}

pub(super) fn serve(
    profile: &Path,
    use_family_default: bool,
    input: impl BufRead + Send,
    output: &mut (impl Write + Send),
) -> Result<(), String> {
    let handler = NaruMcpHandler::new(profile, use_family_default)?;
    handler.check_enabled()?;
    mcp_stdio::serve_streaming(input, output, handler)
}

#[cfg(test)]
mod tests {
    use super::*;
    use naru_browser::profile_control::{self, ExecPollReply, ExecStartReply, PipeCommand, PipeReply, ReplEvalReply, ReplResetReply};
    use naru_browser::profile_family::{handle_cli_request, Request};
    use std::fs;

    const SESSION_ID: &str = "12345678-1234-4abc-8def-1234567890ab";

    #[test]
    fn disabled_family_refuses_the_next_list_and_call_on_the_same_connection() {
        use naru_browser::profile_family::DeveloperPatch;
        struct Output {
            family: Family,
            frames: Vec<Value>,
            current: Vec<u8>,
        }
        impl Write for Output {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.current.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                let frame: Value = serde_json::from_slice(&self.current).unwrap();
                if frame["id"] == 2 {
                    assert!(frame["result"]["tools"].is_array());
                    self.family
                        .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(false))
                        .unwrap();
                }
                self.frames.push(frame);
                self.current.clear();
                Ok(())
            }
        }

        let root = std::env::temp_dir().join(format!("naru-mcp-gate-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let profile = root.join("profile");
        let mut out = Output {
            family: Family::of(&profile).unwrap(),
            frames: vec![],
            current: vec![],
        };
        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_profiles"}}),
        ].map(|v| v.to_string()).join("\n") + "\n";
        serve(&profile, false, wire.as_bytes(), &mut out).unwrap();
        assert_eq!(out.frames.len(), 4);
        for frame in &out.frames[2..] {
            assert_eq!(frame["error"]["code"], -32001);
            assert!(frame.get("result").is_none());
        }
        assert!(serve(&profile, false, &b""[..], &mut Vec::new()).is_err());
        fs::write(root.join("profile.profiles/developer-settings.json"), "{").unwrap();
        assert!(serve(&profile, false, &b""[..], &mut Vec::new()).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_exposes_four_tools_and_streams_exec_progress_and_repl_profile_isolation() {
        let root = std::env::temp_dir().join(format!("naru-mcp-unit-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let default_profile = root.join("default-profile");
        let created = handle_cli_request(
            Some(&default_profile),
            Request::Create {
                name: "보조".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let second_id = created["created"].as_str().unwrap().to_owned();
        let family = Family::of(&default_profile).unwrap();
        let (_, second_dir) = family.member_for_read(Some(&second_id)).unwrap();
        fs::create_dir_all(&default_profile).unwrap();
        fs::create_dir_all(&second_dir).unwrap();

        let make_server = |dir: &Path, label: &'static str| {
            profile_control::serve_with_dev(
                dir,
                |_, _| Ok(()),
                move |cmd, id| match cmd {
                    PipeCommand::ExecStart { source, session_id, .. } => {
                        assert_eq!(source, naru_browser::ai_workspace::ExecSource::Mcp);
                        Ok(PipeReply::ExecStarted(ExecStartReply {
                            session_id: session_id.clone().unwrap_or_else(|| id.to_owned()),
                            run_id: "r_mcp".into(),
                            turn_id: "t_mcp".into(),
                            resumed: session_id.is_some(),
                        }))
                    }
                    PipeCommand::ExecPoll { .. } => Ok(PipeReply::ExecPolled(ExecPollReply {
                        events: vec![
                            json!({"event":"delta","seq":1,"text":"스트리밍 조각"}),
                            json!({"event":"completed","session_id":SESSION_ID,"answer":"최종 응답"}),
                        ],
                        done: true,
                    })),
                    PipeCommand::ExecCancel { .. } => Ok(PipeReply::ExecCancelled),
                    PipeCommand::ReplEval {
                        profile_id,
                        binding_id,
                        reset_context,
                        ..
                    } => Ok(PipeReply::ReplEvaluated(ReplEvalReply {
                        ok: true,
                        binding_id: binding_id.unwrap_or_else(|| id.to_owned()),
                        profile_id,
                        context_reset: reset_context,
                        stdout: format!("from={label}\n"),
                        value: Some(json!(label)),
                        artifacts: Vec::new(),
                        error: None,
                        timed_out: false,
                    })),
                    PipeCommand::ReplReset {
                        profile_id,
                        binding_id,
                    } => Ok(PipeReply::ReplResetDone(ReplResetReply {
                        binding_id,
                        profile_id,
                        context_reset: true,
                    })),
                },
            )
            .unwrap()
        };

        let srv1 = make_server(&default_profile, "default");
        let srv2 = make_server(&second_dir, "second");

        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"exec",
                "arguments":{"prompt":"테스트","session_id":SESSION_ID,"permission_mode":"guard"},
                "_meta":{"progressToken":"tok-9"}
            }})
            .to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
                "name":"exec",
                "arguments":{"prompt":"위험","permission_mode":"full-access"}
            }})
            .to_string(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
                "name":"repl",
                "arguments":{"script":"1 + 1"}
            }})
            .to_string(),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
                "name":"repl",
                "arguments":{"script":"2 + 2","profile_id":second_id}
            }})
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        serve(&default_profile, false, wire.as_bytes(), &mut output).unwrap();
        let frames: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        let list_reply = frames.iter().find(|f| f["id"] == 2).unwrap();
        let names: Vec<&str> = list_reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "browser_profiles",
                "memory_search",
                "projects_list",
                "sessions_list",
                "routines_list",
                "channels_status",
                "vault_status",
                "workspaces_list",
                "settings_summary",
                "remote_devices_list",
                "exec",
                "repl"
            ]
        );

        // Progress notifications arrived for `tok-9`
        assert!(frames.iter().any(|f| {
            f["method"] == "notifications/progress" && f["params"]["progressToken"] == "tok-9"
        }));

        // Exec succeeded with resumed: true
        let exec_ok = frames.iter().find(|f| f["id"] == 3).unwrap();
        assert_eq!(exec_ok["result"]["isError"], false);
        let exec_payload: Value =
            serde_json::from_str(exec_ok["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(exec_payload["resumed"], true);
        assert_eq!(exec_payload["answer"], "최종 응답");

        // `full-access` rejected fail-closed
        let exec_bad = frames.iter().find(|f| f["id"] == 4).unwrap();
        assert_eq!(exec_bad["result"]["isError"], true);

        // Switching `profile_id` in `repl` forced `context_reset == true`
        let repl_second = frames.iter().find(|f| f["id"] == 6).unwrap();
        assert_eq!(repl_second["result"]["isError"], false);
        let repl_payload: Value =
            serde_json::from_str(repl_second["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(repl_payload["context_reset"], true);
        assert_eq!(repl_payload["value"], "second");

        drop(srv1);
        drop(srv2);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn mcp_repl_preserves_client_binding_id_routes_explicit_default_and_resets_on_drop() {
        let root = std::env::temp_dir().join(format!("naru-mcp-repl-drop-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let default_profile = root.join("default-profile");
        let created = handle_cli_request(
            Some(&default_profile),
            Request::Create {
                name: "작업".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let second_id = created["created"].as_str().unwrap().to_owned();
        let family = Family::of(&default_profile).unwrap();
        let (_, second_dir) = family.member_for_read(Some(&second_id)).unwrap();
        fs::create_dir_all(&default_profile).unwrap();
        fs::create_dir_all(&second_dir).unwrap();

        type ResetLog = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>;
        let reset_log = ResetLog::default();
        let make_srv = |dir: &Path, label: &'static str, log: ResetLog| {
            profile_control::serve_with_dev(
                dir,
                |_, _| Ok(()),
                move |cmd, id| match cmd {
                    PipeCommand::ReplEval {
                        profile_id,
                        binding_id,
                        reset_context,
                        ..
                    } => Ok(PipeReply::ReplEvaluated(ReplEvalReply {
                        ok: true,
                        binding_id: binding_id.unwrap_or_else(|| id.to_owned()),
                        profile_id,
                        context_reset: reset_context,
                        stdout: String::new(),
                        value: Some(json!(label)),
                        artifacts: Vec::new(),
                        error: None,
                        timed_out: false,
                    })),
                    PipeCommand::ReplReset {
                        profile_id,
                        binding_id,
                    } => {
                        log.lock().unwrap().push((profile_id.clone(), binding_id.clone()));
                        Ok(PipeReply::ReplResetDone(ReplResetReply {
                            binding_id,
                            profile_id,
                            context_reset: true,
                        }))
                    }
                    _ => Err("unexpected".into()),
                },
            )
            .unwrap()
        };

        let srv_def = make_srv(&default_profile, "DEF", std::sync::Arc::clone(&reset_log));
        let srv_sec = make_srv(&second_dir, "SEC", std::sync::Arc::clone(&reset_log));

        // Serve MCP with `second_dir` as base `--profile`:
        // 1) Call `repl` with `binding_id: "b_keep"` twice -> neither call forces `context_reset: true`!
        // 2) Call `repl` with explicit `profile_id: "default"` -> routes to `DEF` (not `SEC`) and resets `b_keep` on `SEC`.
        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                "name":"repl",
                "arguments":{"script":"1 + 1","binding_id":"b_keep"}
            }})
            .to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"repl",
                "arguments":{"script":"2 + 2","binding_id":"b_keep"}
            }})
            .to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
                "name":"repl",
                "arguments":{"script":"3 + 3","profile_id":"default","binding_id":"b_def"}
            }})
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        serve(&second_dir, false, wire.as_bytes(), &mut output).unwrap();
        let frames: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        let parse_repl = |req_id: i64| -> Value {
            let f = frames.iter().find(|f| f["id"] == req_id).unwrap();
            assert_eq!(f["result"]["isError"], false, "{f}");
            serde_json::from_str(f["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        let r2 = parse_repl(2);
        assert_eq!(r2["value"], "SEC");
        assert_eq!(r2["binding_id"], "b_keep");
        assert_eq!(r2["context_reset"], false);

        let r3 = parse_repl(3);
        assert_eq!(r3["value"], "SEC");
        assert_eq!(r3["binding_id"], "b_keep");
        assert_eq!(r3["context_reset"], false);

        let r4 = parse_repl(4);
        assert_eq!(r4["value"], "DEF");
        assert_eq!(r4["profile_id"], "default");
        assert_eq!(r4["context_reset"], true);

        // `Drop` on `NaruMcpHandler` at the end of `serve()` also reset `b_def` on `"default"`!
        let resets = reset_log.lock().unwrap().clone();
        assert!(resets.contains(&(second_id, Some("b_keep".into()))));
        assert!(resets.contains(&("default".into(), Some("b_def".into()))));

        drop(srv_def);
        drop(srv_sec);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn mcp_config_supports_client_allowlist_and_rejects_unknown_or_control_chars() {
        use crate::command_exit;
        use std::ffi::OsString;

        let dir = std::env::temp_dir().join(format!("naru-mcp-cfg-{}", Uuid::new_v4()));
        let dir_str = dir.to_str().unwrap();

        let exe = std::env::current_exe().unwrap();
        for profile in [None, Some(dir_str)] {
            let configs = naru_browser::mcp_config::all_configs(&exe, profile).unwrap();
            for client in [None, Some("generic"), Some("claude"), Some("codex"), Some("cursor")] {
                let mut args = Vec::new();
                if let Some(path) = profile {
                    args.extend(["--profile", path]);
                }
                args.extend(["mcp", "config"]);
                if let Some(name) = client {
                    args.extend(["--client", name]);
                }
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let code = command_exit(args.into_iter().map(OsString::from), &mut out, &mut err);
                assert_eq!(code, 0, "client={client:?} err={}", String::from_utf8_lossy(&err));
                assert_eq!(out, configs[client.unwrap_or("generic")].as_bytes());
            }
        }

        // Unknown client rejected with exit code 2
        for bad_client in ["vscode", "evil", "", "CODEX"] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(
                ["--profile", dir_str, "mcp", "config", "--client", bad_client].map(OsString::from),
                &mut out,
                &mut err,
            );
            assert_eq!(code, 2, "bad_client={bad_client}");
            assert!(out.is_empty());
        }

        // Control / BiDi characters in profile path rejected fail-closed
        let bidi_path = dir.join("bad\u{202E}profile");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = command_exit(
            ["--profile", bidi_path.to_str().unwrap(), "mcp", "config"].map(OsString::from),
            &mut out,
            &mut err,
        );
        assert_ne!(code, 0);
        assert!(out.is_empty());
    }

    #[test]
    fn mcp_readonly_tools_list_projects_sessions_routines_with_strict_validation_and_isolation() {
        let root = std::env::temp_dir().join(format!("naru-mcp-ro3-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let default_profile = root.join("default-profile");
        let created = handle_cli_request(
            Some(&default_profile),
            Request::Create {
                name: "격리프로필".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let second_id = created["created"].as_str().unwrap().to_owned();
        let family = Family::of(&default_profile).unwrap();
        let (_, second_dir) = family.member_for_read(Some(&second_id)).unwrap();

        let proj_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let conv_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let second_ai = second_dir.join(DATA_DIR_NAME).join("ai");
        fs::create_dir_all(&second_ai).unwrap();
        fs::write(
            second_ai.join("workspace.json"),
            json!({
                "version": 2,
                "active_id": null,
                "projects": [{"id": proj_id, "name": "격리 프로젝트", "instructions": "PRIVATE_PROJECT_INSTRUCTIONS"}],
                "conversations": [{
                    "id": conv_id,
                    "title": "격리 대화",
                    "project_id": proj_id,
                    "provider": "claude-code",
                    "model": "sonnet",
                    "messages": [],
                    "archived": false,
                    "created_at": 10,
                    "updated_at": 20,
                    "runtime": "v1",
                    "session_dir": format!("2026-11-24_{conv_id}")
                }]
            })
            .to_string(),
        )
        .unwrap();

        let routines_dir = second_dir
            .join(DATA_DIR_NAME)
            .join(naru_routines::DIRECTORY_NAME);
        fs::create_dir_all(&routines_dir).unwrap();
        fs::write(
            routines_dir.join(naru_routines::FILE_NAME),
            json!({
                "version": 2,
                "timezone": "UTC",
                "routines": [{
                    "id": "r_00000000000040008000000000000001",
                    "name": "일일 점검",
                    "prompt": "SECRET_ROUTINE_PROMPT_DO_NOT_EXPOSE",
                    "schedule": "DTSTART:20261112T080000\nRRULE:FREQ=DAILY;BYHOUR=9;BYMINUTE=0",
                    "conversation": "new",
                    "tool_mode": "read",
                    "permission_mode": "read-only",
                    "provider": "claude-code",
                    "model": "sonnet",
                    "paused": false,
                    "project_id": proj_id,
                    "anchor_ms": 0,
                    "next_run_at_ms": 60_000,
                    "last_scheduled_at_ms": null,
                    "created_at_ms": 0,
                    "updated_at_ms": 0,
                    "history": []
                }]
            })
            .to_string(),
        )
        .unwrap();

        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
            // Default profile sees empty projects/sessions/routines (profile isolation!)
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"projects_list","arguments":{}}}).to_string(),
            // Second profile sees its own project, session, and redacted routine (NO prompt!)
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"projects_list","arguments":{"profile_id":second_id}}}).to_string(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"sessions_list","arguments":{"profile_id":second_id,"project_id":proj_id,"limit":10,"offset":0}}}).to_string(),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"routines_list","arguments":{"profile_id":second_id}}}).to_string(),
            // Validation failures: unknown field, null field, invalid profile_id, invalid project_id, bad limit/offset
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"projects_list","arguments":{"extra":true}}}).to_string(),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"projects_list","arguments":{"profile_id":null}}}).to_string(),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"routines_list","arguments":{"profile_id":"../escape"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"sessions_list","arguments":{"project_id":"not-a-uuid"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"sessions_list","arguments":{"limit":101}}}).to_string(),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"sessions_list","arguments":{"offset":10001}}}).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        serve(&default_profile, false, wire.as_bytes(), &mut output).unwrap();
        let frames: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // All 3 new tools have readOnlyHint: true and openWorldHint: false
        let list_reply = frames.iter().find(|f| f["id"] == 2).unwrap();
        for tool_name in ["projects_list", "sessions_list", "routines_list"] {
            let entry = list_reply["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == tool_name)
                .unwrap();
            assert_eq!(entry["annotations"]["readOnlyHint"], true, "{tool_name}");
            assert_eq!(entry["annotations"]["openWorldHint"], false, "{tool_name}");
            assert_eq!(entry["inputSchema"]["additionalProperties"], false, "{tool_name}");
        }

        let parse_ok = |req_id: i64| -> Value {
            let f = frames.iter().find(|f| f["id"] == req_id).unwrap();
            assert_eq!(f["result"]["isError"], false, "id={req_id} frame={f}");
            serde_json::from_str(f["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        assert_eq!(parse_ok(3)["total"], 0);
        let p4 = parse_ok(4);
        assert_eq!(p4["total"], 1);
        assert_eq!(p4["projects"][0]["id"], proj_id);
        assert!(!p4.to_string().contains("PRIVATE_PROJECT_INSTRUCTIONS"));

        let p5 = parse_ok(5);
        assert_eq!(p5["total"], 1);
        assert_eq!(p5["sessions"][0]["id"], conv_id);

        let p6 = parse_ok(6);
        assert_eq!(p6["total"], 1);
        assert_eq!(p6["routines"][0]["id"], "r_00000000000040008000000000000001");
        assert_eq!(p6["routines"][0]["schedule_kind"], "daily");
        assert_eq!(p6["routines"][0]["tool_mode"], "read");
        assert_eq!(p6["routines"][0]["permission_mode"], "read-only");
        assert!(p6["routines"][0].get("prompt").is_none());
        assert!(!p6.to_string().contains("SECRET_ROUTINE_PROMPT_DO_NOT_EXPOSE"));

        for bad_id in 7..=12 {
            let f = frames.iter().find(|f| f["id"] == bad_id).unwrap();
            assert_eq!(f["result"]["isError"], true, "expected error for id={bad_id}: {f}");
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn mcp_exposes_ten_tools_and_enforces_readonly_profile_isolation() {
        let root = std::env::temp_dir().join(format!("naru-mcp-ro10-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let default_profile = root.join("default-profile");
        let created = handle_cli_request(
            Some(&default_profile),
            Request::Create {
                name: "분리프로필".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let second_id = created["created"].as_str().unwrap().to_owned();
        let family = Family::of(&default_profile).unwrap();
        let (_, second_dir) = family.member_for_read(Some(&second_id)).unwrap();
        let second_naru = second_dir.join(DATA_DIR_NAME);
        fs::create_dir_all(&second_naru).unwrap();

        // Populate second profile channels.json with sensitive reply text & secret query URL
        fs::write(
            second_naru.join(naru_channels::CHANNELS_FILE),
            json!({
                "version": 1,
                "webhooks": [
                    {"hook_id": "wh_1", "label": "CI", "routine_id": "r_1", "enabled": true},
                    {"hook_id": "wh_2", "label": "Off", "routine_id": "r_2", "enabled": false}
                ],
                "channels": [
                    {
                        "id": "ch_1",
                        "kind": "slack",
                        "label": "Ops",
                        "outbound_url": "https://hooks.slack.com/services/T/B/SECRET_TOKEN_PATH?token=leak123",
                        "sender_allowlist": ["U1"],
                        "enabled": true
                    }
                ],
                "seen_deliveries": ["d1", "d2"],
                "pending_replies": [
                    {
                        "id": "rep_1",
                        "channel_id": "ch_1",
                        "recipient_id": "U1",
                        "text": "TOP_SECRET_REPLY_TEXT",
                        "created_at_unix": 100
                    },
                    {
                        "id": "rep_2",
                        "channel_id": "ch_1",
                        "recipient_id": "U1",
                        "text": "TOP_SECRET_INFLIGHT_TEXT",
                        "created_at_unix": 101,
                        "approved_at_unix": 102,
                        "in_flight_since_unix": 103
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // Populate second profile v1.3.0 vault envelope (with `hello_slot`), origins, and passkeys
        fs::write(
            second_naru.join(VAULT_LOCK_FILE),
            json!({
                "version": 1,
                "master_slot": {
                    "salt_b64": "SECRET_SALT_VALUE",
                    "nonce_b64": "SECRET_NONCE_VALUE",
                    "ciphertext_b64": "SECRET_CIPHERTEXT_VALUE"
                },
                "recovery_slot": {
                    "salt_b64": "REC_SALT",
                    "nonce_b64": "REC_NONCE",
                    "ciphertext_b64": "REC_CIPHER"
                },
                "hello_slot": {
                    "version": 1,
                    "nonce_b64": "HELLO_NONCE",
                    "dpapi_blob_b64": "HELLO_DPAPI_SECRET"
                },
                "has_windows_hello": true,
                "auto_lock_idle_secs": 600
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            second_naru.join(VAULT_ORIGINS_FILE),
            json!({
                "version": 1,
                "bindings": {
                    "github": {"origin": "https://github.com", "username_label": "dev", "updated_at_unix": 100}
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            second_naru.join(VAULT_PASSKEYS_FILE),
            json!({
                "version": 1,
                "entries": [
                    {
                        "id": "11111111-1111-4111-8111-111111111111",
                        "rp_id": "github.com",
                        "origin": "https://github.com",
                        "credential_id_b64url": "cred_id_0123456789abcdef",
                        "user_display_name": "dev",
                        "created_at_unix": 100
                    },
                    {
                        "id": "22222222-2222-4222-8222-222222222222",
                        "rp_id": "example.com",
                        "origin": "https://example.com",
                        "credential_id_b64url": "cred_id_fedcba9876543210",
                        "user_display_name": "dev2",
                        "created_at_unix": 101
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // Populate second profile remote_devices.json with forbidden secret fields that must be stripped
        fs::write(
            second_naru.join("remote_devices.json"),
            json!({
                "endpoint_origin": "https://sync.example.org",
                "account_id": "acct_1",
                "device_id": "dev-home",
                "token": "dev-home.SUPER_SECRET_BEARER_TOKEN_1234567890",
                "admin_secret": "ADMIN_SECRET_NEVER_LEAK",
                "devices": [
                    {
                        "id": "dev-home",
                        "label": "Home\u{202E}PC",
                        "last_seen_unix": 1700000100,
                        "revoked": false,
                        "device_secret": "DEVICE_SECRET_NEVER_LEAK"
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
            // Default profile sees empty/uninitialized state (strict profile isolation)
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"channels_status","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"vault_status","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"remote_devices_list","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"workspaces_list","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"settings_summary","arguments":{}}}).to_string(),
            // Second profile reads its isolated data cleanly with zero secret leakage
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"channels_status","arguments":{"profile_id":second_id}}}).to_string(),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"vault_status","arguments":{"profile_id":second_id}}}).to_string(),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"remote_devices_list","arguments":{"profile_id":second_id}}}).to_string(),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"workspaces_list","arguments":{"profile_id":second_id}}}).to_string(),
            json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"settings_summary","arguments":{"profile_id":second_id}}}).to_string(),
            // Reject null, unknown, and traversal profile_id fields
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"channels_status","arguments":{"profile_id":null}}}).to_string(),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"vault_status","arguments":{"extra":1}}}).to_string(),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"remote_devices_list","arguments":{"profile_id":"../escape"}}}).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        serve(&default_profile, false, wire.as_bytes(), &mut output).unwrap();
        let frames: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        let list_reply = frames.iter().find(|f| f["id"] == 2).unwrap();
        let tools_arr = list_reply["result"]["tools"].as_array().unwrap();
        assert_eq!(tools_arr.len(), 12);
        for name in [
            "channels_status",
            "vault_status",
            "workspaces_list",
            "settings_summary",
            "remote_devices_list",
        ] {
            let entry = tools_arr.iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(entry["annotations"]["readOnlyHint"], true, "{name}");
            assert_eq!(entry["annotations"]["openWorldHint"], false, "{name}");
            assert_eq!(entry["inputSchema"]["additionalProperties"], false, "{name}");
        }

        let parse_ok = |req_id: i64| -> Value {
            let f = frames.iter().find(|f| f["id"] == req_id).unwrap();
            assert_eq!(f["result"]["isError"], false, "id={req_id} frame={f}");
            serde_json::from_str(f["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        // Default profile isolation checks
        let d_ch = parse_ok(3);
        assert_eq!(d_ch["webhook_count"], 0);
        assert_eq!(d_ch["channel_count"], 0);
        let d_v = parse_ok(4);
        assert_eq!(d_v["initialized"], false);
        assert_eq!(d_v["has_windows_hello"], false);
        assert_eq!(d_v["passkey_count"], 0);
        let d_r = parse_ok(5);
        assert_eq!(d_r["configured"], false);
        assert_eq!(d_r["devices"].as_array().unwrap().len(), 0);
        let d_w = parse_ok(12);
        assert_eq!(d_w["ok"], true);
        assert_eq!(d_w["total"], 0);
        let d_st = parse_ok(13);
        assert_eq!(d_st["ok"], true);
        assert_eq!(d_st["search_engine"], naru_browser::browser_settings::DEFAULT_ENGINE);

        // Second profile checks + zero secret leakage
        let s_ch = parse_ok(6);
        assert_eq!(s_ch["webhook_count"], 2);
        assert_eq!(s_ch["enabled_webhook_count"], 1);
        assert_eq!(s_ch["channel_count"], 1);
        assert_eq!(s_ch["enabled_channel_count"], 1);
        assert_eq!(s_ch["pending_reply_count"], 2);
        assert_eq!(s_ch["approved_reply_count"], 1);
        assert_eq!(s_ch["in_flight_reply_count"], 1);
        assert_eq!(s_ch["seen_delivery_count"], 2);
        let s_ch_str = s_ch.to_string();
        assert!(!s_ch_str.contains("TOP_SECRET_REPLY_TEXT"));
        assert!(!s_ch_str.contains("SECRET_TOKEN_PATH"));
        assert!(!s_ch_str.contains("leak123"));

        let s_v = parse_ok(7);
        assert_eq!(s_v["initialized"], true);
        assert_eq!(s_v["has_master_password"], true);
        assert_eq!(s_v["has_windows_hello"], true);
        assert_eq!(s_v["has_recovery_key"], true);
        assert_eq!(s_v["entry_count"], 1);
        assert_eq!(s_v["passkey_count"], 2);
        assert_eq!(s_v["auto_lock_idle_secs"], 600);
        let s_v_str = s_v.to_string();
        for forbidden in [
            "SECRET_SALT_VALUE",
            "SECRET_NONCE_VALUE",
            "SECRET_CIPHERTEXT_VALUE",
            "HELLO_DPAPI_SECRET",
            "cred_id_",
        ] {
            assert!(!s_v_str.contains(forbidden), "vault_status leaked {forbidden}: {s_v_str}");
        }

        let s_r = parse_ok(8);
        assert_eq!(s_r["configured"], true);
        assert_eq!(s_r["endpoint_origin"], "https://sync.example.org");
        assert_eq!(s_r["account_id"], "acct_1");
        assert_eq!(s_r["device_id"], "dev-home");
        assert_eq!(s_r["devices"][0]["id"], "dev-home");
        assert_eq!(s_r["devices"][0]["label"], "HomePC");
        assert_eq!(s_r["devices"][0]["revoked"], false);
        let s_r_str = s_r.to_string();
        assert!(!s_r_str.contains("SUPER_SECRET_BEARER_TOKEN"));
        assert!(!s_r_str.contains("ADMIN_SECRET_NEVER_LEAK"));
        assert!(!s_r_str.contains("DEVICE_SECRET_NEVER_LEAK"));

        let s_w = parse_ok(14);
        assert_eq!(s_w["ok"], true);
        assert_eq!(s_w["profile_id"], second_id);
        assert!(s_w["sessions"].is_array());
        let s_st = parse_ok(15);
        assert_eq!(s_st["ok"], true);
        assert_eq!(s_st["profile_id"], second_id);
        assert!(s_st["search_engine"].is_string());

        for bad_id in 9..=11 {
            let f = frames.iter().find(|f| f["id"] == bad_id).unwrap();
            assert_eq!(f["result"]["isError"], true, "expected error for id={bad_id}: {f}");
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn mcp_family_binding_follows_default_cli_profile_and_policy_across_distinct_families() {
        use crate::command_exit;
        use naru_browser::profile_family::DeveloperPatch;
        use std::ffi::OsString;

        let root = std::env::temp_dir().join(format!("naru-mcp-family-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();

        // Family A: default + named member with distinct projects
        let family_a_base = root.join("FamilyA");
        fs::create_dir(&family_a_base).unwrap();
        let created_a = handle_cli_request(
            Some(&family_a_base),
            Request::Create {
                name: "업무A".into(),
            },
            |_| panic!("must not launch browser"),
        )
        .unwrap();
        let sec_a_id = created_a["created"].as_str().unwrap().to_owned();
        let family_a = Family::of(&family_a_base).unwrap();
        let (_, sec_a_dir) = family_a.member_for_read(Some(&sec_a_id)).unwrap();
        fs::create_dir_all(&sec_a_dir).unwrap();

        let write_project = |profile_dir: &Path, proj_id: &str, title: &str| {
            let ai_dir = profile_dir.join(DATA_DIR_NAME).join("ai");
            fs::create_dir_all(&ai_dir).unwrap();
            fs::write(
                ai_dir.join("workspace.json"),
                json!({
                    "version": 2,
                    "active_id": null,
                    "projects": [{"id": proj_id, "name": title, "instructions": ""}],
                    "conversations": []
                })
                .to_string(),
            )
            .unwrap();
        };
        let proj_a_default = "11111111-1111-4111-8111-111111111111";
        let proj_a_named = "22222222-2222-4222-8222-222222222222";
        write_project(&family_a_base, proj_a_default, "기본A프로젝트");
        write_project(&sec_a_dir, proj_a_named, "업무A프로젝트");

        family_a
            .set_developer_setting(DeveloperPatch::DefaultCliProfile(&sec_a_id))
            .unwrap();
        family_a
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(true))
            .unwrap();

        // Family B: external MCP disabled, separate project
        let family_b_base = root.join("FamilyB");
        fs::create_dir(&family_b_base).unwrap();
        let family_b = Family::of(&family_b_base).unwrap();
        write_project(&family_b_base, "33333333-3333-4333-8333-333333333333", "B프로젝트");
        family_b
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(false))
            .unwrap();

        // Copied config for Family A emits `--profile-family <family_a_base>`
        let (mut cfg_out, mut cfg_err) = (Vec::new(), Vec::new());
        let cfg_code = command_exit(
            [
                "--profile-family",
                family_a_base.to_str().unwrap(),
                "mcp",
                "config",
                "--client",
                "claude",
            ]
            .map(OsString::from),
            &mut cfg_out,
            &mut cfg_err,
        );
        assert_eq!(cfg_code, 0, "{}", String::from_utf8_lossy(&cfg_err));
        let cfg_json: Value = serde_json::from_slice(&cfg_out).unwrap();
        assert_eq!(
            cfg_json["mcpServers"]["naru"]["args"],
            json!(["--profile-family", family_a_base.to_str().unwrap(), "mcp"])
        );

        // Family B is refused because its `external_mcp_enabled` is false
        assert!(serve(&family_b_base, true, &b""[..], &mut Vec::new()).is_err());

        // Family A follows `default_cli_profile == sec_a_id`, then dynamically follows switch to `default`,
        // and then enforces `external_mcp_enabled == false`!
        struct DynamicSwitchOutput {
            family: Family,
            frames: Vec<Value>,
            current: Vec<u8>,
            sec_a_id: String,
        }
        impl Write for DynamicSwitchOutput {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.current.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                let frame: Value = serde_json::from_slice(&self.current).unwrap();
                if frame["id"] == 2 {
                    self.family
                        .set_developer_setting(DeveloperPatch::DefaultCliProfile(DEFAULT_ID))
                        .unwrap();
                } else if frame["id"] == 3 {
                    self.family
                        .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(false))
                        .unwrap();
                }
                let _ = &self.sec_a_id;
                self.frames.push(frame);
                self.current.clear();
                Ok(())
            }
        }

        let wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"projects_list","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"projects_list","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"projects_list","arguments":{}}}).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut dyn_out = DynamicSwitchOutput {
            family: Family::of(&family_a_base).unwrap(),
            frames: Vec::new(),
            current: Vec::new(),
            sec_a_id: sec_a_id.clone(),
        };
        // Even if initialized from named member `sec_a_dir` with `use_family_default = true`,
        // NaruMcpHandler normalizes to the family base and follows `default_cli_profile`.
        serve(&sec_a_dir, true, wire.as_bytes(), &mut dyn_out).unwrap();
        let parse_call = |frames: &[Value], req_id: i64| -> Value {
            let f = frames.iter().find(|f| f["id"] == req_id).unwrap();
            assert_eq!(f["result"]["isError"], false, "id={req_id} frame={f}");
            serde_json::from_str(f["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };

        let first = parse_call(&dyn_out.frames, 2);
        assert_eq!(first["profile_id"], sec_a_id);
        assert_eq!(first["projects"][0]["id"], proj_a_named);

        let second = parse_call(&dyn_out.frames, 3);
        assert_eq!(second["profile_id"], DEFAULT_ID);
        assert_eq!(second["projects"][0]["id"], proj_a_default);

        let third = dyn_out.frames.iter().find(|f| f["id"] == 4).unwrap();
        assert_eq!(third["error"]["code"], -32001);

        // Explicit `--profile <sec_a_dir>` (`use_family_default = false`) remains pinned to `sec_a_id`
        // even though Family A's `default_cli_profile` is now `"default"` (after re-enabling MCP).
        family_a
            .set_developer_setting(DeveloperPatch::ExternalMcpEnabled(true))
            .unwrap();
        let explicit_wire = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": naru_browser::mcp_client::PROTOCOL_VERSION,
                "capabilities":{},
                "clientInfo":{"name":"t","version":"1"}
            }})
            .to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"projects_list","arguments":{}}}).to_string(),
        ]
        .join("\n")
            + "\n";
        let mut explicit_out = Vec::new();
        serve(&sec_a_dir, false, explicit_wire.as_bytes(), &mut explicit_out).unwrap();
        let explicit_frames: Vec<Value> = String::from_utf8(explicit_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let pinned = parse_call(&explicit_frames, 2);
        assert_eq!(pinned["profile_id"], sec_a_id);
        assert_eq!(pinned["projects"][0]["id"], proj_a_named);

        fs::remove_dir_all(&root).unwrap();
    }
}
