//! Read-only browser settings inspection (`search`, `adblock`, `tab-sleep`, `extensions`,
//! `shortcuts`, `summary`) for `naru-cli`.
//!
//! Reads profile configuration files strictly via `profile_file::open` +
//! `verify_single_link_regular_file` + bounded read caps, never writes to disk,
//! redacts credentials/queries/fragments from URLs, and never exposes local
//! filesystem extension paths (`path` / `managed_dir`).

#[cfg(windows)]
use naru_browser::adblock::{self, AdblockConfig, ADBLOCK_PREFS_FILE};
#[cfg(windows)]
use naru_browser::shell_core::DATA_DIR_NAME;
#[cfg(not(windows))]
const DATA_DIR_NAME: &str = "naru";

use naru_browser::{
    browser_extensions::{self, ExtensionSource, EXTENSIONS_FILE},
    browser_settings::{self, MAX_SETTINGS_BYTES, SETTINGS_FILE},
    channels,
    shortcut_store::{self, KeyChord, ShortcutCommand, ShortcutStore},
    tab_sleep::{self, TabSleepConfig, TAB_SLEEP_PREFS_FILE},
};
use serde::Serialize;
use serde_json::json;
use std::{
    io::{Read, Write},
    path::Path,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::{
    channels_cli::{redact_outbound_url, redact_search_template_url},
    profile_file, verify_single_link_regular_file, BAD_ARGS, OUTPUT_ERROR,
};

const SHORTCUTS_FILE: &str = "shortcuts.json";
const MAX_SHORTCUTS_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Summary,
    Search,
    Adblock,
    TabSleep,
    Extensions,
    Shortcuts,
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["summary"] => Ok(Command::Summary),
        ["search"] => Ok(Command::Search),
        ["adblock"] => Ok(Command::Adblock),
        ["tab-sleep"] => Ok(Command::TabSleep),
        ["extensions"] => Ok(Command::Extensions),
        ["shortcuts"] => Ok(Command::Shortcuts),
        _ => Err(BAD_ARGS),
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

fn read_bounded_checked_file(
    profile: &Path,
    subdir: &[&str],
    file_name: &str,
    subject: &str,
    max_bytes: usize,
) -> Result<Option<(Vec<u8>, std::path::PathBuf)>, String> {
    let Some((file, path)) = profile_file::open(profile, subdir, file_name, subject)? else {
        return Ok(None);
    };
    verify_single_link_regular_file(&file, subject, &path)?;
    let mut bytes = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error(subject, &path, err))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "{subject} 크기가 허용 상한({max_bytes}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    Ok(Some((bytes, path)))
}

#[derive(Debug, Serialize)]
struct CustomEngineDto {
    keyword: String,
    name: String,
    origin: String,
    has_query_placeholder: bool,
}

#[derive(Debug, Serialize)]
struct SearchSettingsDto {
    search_engine: String,
    custom_engines: Vec<CustomEngineDto>,
}

fn load_search_settings(profile: &Path) -> Result<SearchSettingsDto, String> {
    let Some((bytes, _path)) = read_bounded_checked_file(
        profile,
        &[],
        SETTINGS_FILE,
        "브라우저 설정 파일",
        MAX_SETTINGS_BYTES,
    )?
    else {
        return Ok(SearchSettingsDto {
            search_engine: browser_settings::DEFAULT_ENGINE.to_owned(),
            custom_engines: Vec::new(),
        });
    };
    let parsed = browser_settings::parse_and_validate_settings_bytes(&bytes)?;
    let custom_engines = parsed
        .custom_engines
        .into_iter()
        .map(|eng| {
            let (origin, has_query_placeholder) = redact_search_template_url(&eng.url_template);
            CustomEngineDto {
                keyword: sanitize_text(&eng.keyword),
                name: sanitize_text(&eng.name),
                origin,
                has_query_placeholder,
            }
        })
        .collect();
    Ok(SearchSettingsDto {
        search_engine: parsed.search_engine,
        custom_engines,
    })
}

#[derive(Debug, Serialize)]
struct AdblockSubDto {
    id: String,
    name: String,
    url: String,
    enabled: bool,
    builtin: bool,
    rule_count: usize,
    last_updated_ms: u64,
    has_error: bool,
}

#[derive(Debug, Serialize)]
struct AdblockSettingsDto {
    enabled: bool,
    auto_update_hours: u32,
    custom_rule_count: usize,
    subscriptions: Vec<AdblockSubDto>,
}

#[cfg(windows)]
fn load_adblock_settings(profile: &Path) -> Result<AdblockSettingsDto, String> {
    let cfg = match read_bounded_checked_file(
        profile,
        &[DATA_DIR_NAME],
        ADBLOCK_PREFS_FILE,
        "광고 차단 설정 파일",
        adblock::MAX_PREFS_BYTES,
    )? {
        Some((bytes, path)) => {
            let parsed: AdblockConfig = serde_json::from_slice(&bytes).map_err(|_| {
                format!("광고 차단 설정 파일 형식이 손상되었습니다 ({}).", path.display())
            })?;
            if parsed.version != 1 {
                return Err(format!(
                    "지원하지 않는 광고 차단 설정 버전입니다 ({}).",
                    parsed.version
                ));
            }
            parsed
        }
        None => AdblockConfig::default(),
    };
    Ok(AdblockSettingsDto {
        enabled: cfg.enabled,
        auto_update_hours: cfg.auto_update_hours,
        custom_rule_count: cfg.custom_rules.len(),
        subscriptions: cfg
            .subscriptions
            .into_iter()
            .map(|sub| AdblockSubDto {
                id: sanitize_text(&sub.id),
                name: sanitize_text(&sub.name),
                url: redact_outbound_url(&sub.url),
                enabled: sub.enabled,
                builtin: sub.builtin,
                rule_count: sub.rule_count,
                last_updated_ms: sub.last_updated_ms,
                has_error: sub.last_error.is_some(),
            })
            .collect(),
    })
}

#[cfg(not(windows))]
fn load_adblock_settings(_profile: &Path) -> Result<AdblockSettingsDto, String> {
    Err("광고 차단 설정 조회는 Windows 환경에서만 지원됩니다.".to_owned())
}

#[derive(Debug, Serialize)]
struct TabSleepSettingsDto {
    enabled: bool,
    sleep_after_secs: u64,
    exempt_hosts: Vec<String>,
}

fn load_tab_sleep_settings(profile: &Path) -> Result<TabSleepSettingsDto, String> {
    let cfg = match read_bounded_checked_file(
        profile,
        &[DATA_DIR_NAME],
        TAB_SLEEP_PREFS_FILE,
        "탭 절전 설정 파일",
        tab_sleep::MAX_PREFS_BYTES,
    )? {
        Some((bytes, path)) => {
            let parsed: TabSleepConfig = serde_json::from_slice(&bytes).map_err(|_| {
                format!("탭 절전 설정 파일 형식이 손상되었습니다 ({}).", path.display())
            })?;
            if parsed.version != tab_sleep::SCHEMA_VERSION {
                return Err(format!(
                    "지원하지 않는 탭 절전 설정 버전입니다 ({}).",
                    parsed.version
                ));
            }
            parsed.normalized()
        }
        None => TabSleepConfig::default(),
    };
    Ok(TabSleepSettingsDto {
        enabled: cfg.enabled,
        sleep_after_secs: cfg.sleep_after_secs,
        exempt_hosts: cfg.exempt_hosts.into_iter().map(|h| sanitize_text(&h)).collect(),
    })
}

#[derive(Debug, Serialize)]
struct ExtensionDto {
    id: String,
    name: String,
    version: String,
    source: &'static str,
    enabled: bool,
    pinned: bool,
    user_shortcut: String,
}

fn extension_source_str(src: ExtensionSource) -> &'static str {
    match src {
        ExtensionSource::Unpacked => "unpacked",
        ExtensionSource::Cws => "cws",
        ExtensionSource::CrxFile => "crx_file",
    }
}

fn load_extensions_settings(profile: &Path) -> Result<Vec<ExtensionDto>, String> {
    let Some((bytes, _path)) = read_bounded_checked_file(
        profile,
        &[DATA_DIR_NAME],
        EXTENSIONS_FILE,
        "확장 프로그램 설정 파일",
        browser_extensions::MAX_REGISTRY_BYTES,
    )?
    else {
        return Ok(Vec::new());
    };
    let extensions = browser_extensions::parse_registry_bytes(&bytes)?;
    Ok(extensions
        .into_iter()
        .map(|ext| ExtensionDto {
            id: sanitize_text(&ext.id),
            name: sanitize_text(&ext.name),
            version: sanitize_text(&ext.version),
            source: extension_source_str(ext.source),
            enabled: ext.enabled,
            pinned: ext.pinned,
            user_shortcut: sanitize_text(&ext.user_shortcut),
        })
        .collect())
}

#[derive(Debug, Serialize)]
struct ShortcutEntryDto {
    command: String,
    binding: Option<String>,
    is_default: bool,
}

#[derive(Debug, Serialize)]
struct ShortcutsSettingsDto {
    corrupt_preserved: bool,
    customized_count: usize,
    shortcuts: Vec<ShortcutEntryDto>,
}

fn command_name(cmd: ShortcutCommand) -> String {
    serde_json::to_value(cmd)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{cmd:?}"))
}

fn format_chord(chord: &KeyChord) -> String {
    let mut parts = Vec::with_capacity(4);
    if chord.modifiers.ctrl {
        parts.push("Ctrl".to_owned());
    }
    if chord.modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if chord.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    parts.push(sanitize_text(&chord.code));
    parts.join("+")
}

fn load_shortcuts_settings(profile: &Path) -> Result<ShortcutsSettingsDto, String> {
    let defaults = shortcut_store::default_bindings();
    let mut bindings = defaults.clone();
    let mut corrupt_preserved = false;

    if let Some((bytes, _)) = read_bounded_checked_file(
        profile,
        &[DATA_DIR_NAME],
        SHORTCUTS_FILE,
        "단축키 설정 파일",
        MAX_SHORTCUTS_BYTES,
    )? {
        match ShortcutStore::parse_bindings_bytes(&bytes) {
            Ok(parsed_bindings) => {
                bindings = parsed_bindings;
            }
            Err(_) => {
                corrupt_preserved = true;
            }
        }
    }

    let mut customized_count = 0usize;
    let mut shortcuts = Vec::with_capacity(ShortcutCommand::ALL.len());
    for &cmd in ShortcutCommand::ALL {
        let cur = bindings.get(&cmd).and_then(|c| c.as_ref());
        let def = defaults.get(&cmd).and_then(|c| c.as_ref());
        let is_default = cur == def;
        if !is_default {
            customized_count += 1;
        }
        shortcuts.push(ShortcutEntryDto {
            command: command_name(cmd),
            binding: cur.map(format_chord),
            is_default,
        });
    }

    Ok(ShortcutsSettingsDto {
        corrupt_preserved,
        customized_count,
        shortcuts,
    })
}

pub(super) fn summary_dto(profile: &Path) -> Result<serde_json::Value, String> {
    let search = load_search_settings(profile)?;
    let adblock = load_adblock_settings(profile)?;
    let tab_sleep = load_tab_sleep_settings(profile)?;
    let extensions = load_extensions_settings(profile)?;
    let shortcuts = load_shortcuts_settings(profile)?;
    let enabled_ext_count = extensions.iter().filter(|e| e.enabled).count();
    let enabled_sub_count = adblock.subscriptions.iter().filter(|s| s.enabled).count();
    Ok(json!({
        "ok": true,
        "search_engine": search.search_engine,
        "custom_engines_count": search.custom_engines.len(),
        "adblock_enabled": adblock.enabled,
        "adblock_subscriptions_enabled": enabled_sub_count,
        "tab_sleep_enabled": tab_sleep.enabled,
        "tab_sleep_after_secs": tab_sleep.sleep_after_secs,
        "extensions_total": extensions.len(),
        "extensions_enabled": enabled_ext_count,
        "shortcuts_customized": shortcuts.customized_count,
        "shortcuts_corrupt_preserved": shortcuts.corrupt_preserved,
    }))
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    let write_res = match command {
        Command::Summary => {
            let search = load_search_settings(profile)?;
            let adblock = load_adblock_settings(profile)?;
            let tab_sleep = load_tab_sleep_settings(profile)?;
            let extensions = load_extensions_settings(profile)?;
            let shortcuts = load_shortcuts_settings(profile)?;
            let enabled_ext_count = extensions.iter().filter(|e| e.enabled).count();
            let enabled_sub_count = adblock.subscriptions.iter().filter(|s| s.enabled).count();
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({
                        "ok": true,
                        "search_engine": search.search_engine,
                        "custom_engines_count": search.custom_engines.len(),
                        "adblock_enabled": adblock.enabled,
                        "adblock_subscriptions_enabled": enabled_sub_count,
                        "tab_sleep_enabled": tab_sleep.enabled,
                        "tab_sleep_after_secs": tab_sleep.sleep_after_secs,
                        "extensions_total": extensions.len(),
                        "extensions_enabled": enabled_ext_count,
                        "shortcuts_customized": shortcuts.customized_count,
                        "shortcuts_corrupt_preserved": shortcuts.corrupt_preserved,
                    })
                )
            } else {
                let sc_note = if shortcuts.corrupt_preserved {
                    " (손상된 shortcuts.json 보존됨 · 기본값 표시)"
                } else {
                    ""
                };
                writeln!(
                    output,
                    "검색 엔진\t{} (사용자 정의 {}개)\n광고 차단\t{} (활성 구독 {}개)\n탭 절전\t{} ({}초)\n확장 프로그램\t{}개 (활성 {}개)\n단축키\t사용자 지정 {}개{}",
                    search.search_engine,
                    search.custom_engines.len(),
                    if adblock.enabled { "enabled" } else { "disabled" },
                    enabled_sub_count,
                    if tab_sleep.enabled { "enabled" } else { "disabled" },
                    tab_sleep.sleep_after_secs,
                    extensions.len(),
                    enabled_ext_count,
                    shortcuts.customized_count,
                    sc_note
                )
            }
        }
        Command::Search => {
            let search = load_search_settings(profile)?;
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({
                        "ok": true,
                        "search_engine": search.search_engine,
                        "custom_engines": search.custom_engines,
                    })
                )
            } else {
                (|| -> std::io::Result<()> {
                    writeln!(output, "기본 검색 엔진\t{}", search.search_engine)?;
                    for eng in &search.custom_engines {
                        let placeholder_note = if eng.has_query_placeholder {
                            "has_query"
                        } else {
                            "no_query"
                        };
                        writeln!(
                            output,
                            "!{}\t{}\t{}\t{}",
                            eng.keyword, eng.name, eng.origin, placeholder_note
                        )?;
                    }
                    Ok(())
                })()
            }
        }
        Command::Adblock => {
            let adblock = load_adblock_settings(profile)?;
            if as_json {
                writeln!(output, "{}", json!({ "ok": true, "adblock": adblock }))
            } else {
                (|| -> std::io::Result<()> {
                    writeln!(
                        output,
                        "광고 차단\t{}\n자동 업데이트(시간)\t{}\n사용자 규칙 수\t{}",
                        if adblock.enabled { "enabled" } else { "disabled" },
                        adblock.auto_update_hours,
                        adblock.custom_rule_count
                    )?;
                    for sub in &adblock.subscriptions {
                        let state = if sub.enabled { "enabled" } else { "disabled" };
                        writeln!(
                            output,
                            "{}\t{}\t{}\t{} rules",
                            sub.id, state, sub.name, sub.rule_count
                        )?;
                    }
                    Ok(())
                })()
            }
        }
        Command::TabSleep => {
            let sleep = load_tab_sleep_settings(profile)?;
            if as_json {
                writeln!(output, "{}", json!({ "ok": true, "tab_sleep": sleep }))
            } else {
                writeln!(
                    output,
                    "탭 절전\t{}\n유휴 시간(초)\t{}\n예외 호스트 수\t{}",
                    if sleep.enabled { "enabled" } else { "disabled" },
                    sleep.sleep_after_secs,
                    sleep.exempt_hosts.len()
                )
            }
        }
        Command::Extensions => {
            let extensions = load_extensions_settings(profile)?;
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "extensions": extensions, "total": extensions.len() })
                )
            } else if extensions.is_empty() {
                writeln!(output, "등록된 확장 프로그램이 없습니다.")
            } else {
                extensions.iter().try_for_each(|ext| {
                    let state = if ext.enabled { "enabled" } else { "disabled" };
                    writeln!(
                        output,
                        "{}\t{}\t{}\tv{}\t{}",
                        ext.id, ext.source, state, ext.version, ext.name
                    )
                })
            }
        }
        Command::Shortcuts => {
            let shortcuts = load_shortcuts_settings(profile)?;
            if as_json {
                writeln!(output, "{}", json!({ "ok": true, "shortcuts": shortcuts }))
            } else {
                (|| -> std::io::Result<()> {
                    if shortcuts.corrupt_preserved {
                        writeln!(output, "경고\t손상된 shortcuts.json 보존됨 (기본값 표시)")?;
                    }
                    shortcuts.shortcuts.iter().try_for_each(|item| {
                        writeln!(
                            output,
                            "{}\t{}\t{}",
                            item.command,
                            item.binding.as_deref().unwrap_or("unbound"),
                            if item.is_default { "default" } else { "custom" }
                        )
                    })
                })()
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
            Self(std::env::temp_dir().join(format!("naru-settings-cli-{}", Uuid::new_v4())))
        }
        fn write_root_file(&self, name: &str, payload: &Value) {
            fs::create_dir_all(&self.0).unwrap();
            fs::write(self.0.join(name), payload.to_string()).unwrap();
        }
        fn write_naru_file(&self, name: &str, raw: &str) {
            let dir = self.0.join(DATA_DIR_NAME);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), raw).unwrap();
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
    fn settings_cli_reads_all_sections_without_creating_profile_or_leaking_paths() {
        let profile = TempProfile::new();
        let (code, out, err) = profile.invoke(&["--json", "settings", "summary"]);
        assert_eq!(code, 0, "{err}");
        let sum: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(sum["ok"], true);
        assert_eq!(sum["search_engine"], "duckduckgo");
        assert_eq!(sum["adblock_enabled"], true);
        assert_eq!(sum["tab_sleep_enabled"], true);
        assert_eq!(sum["extensions_total"], 0);
        assert!(!profile.0.exists(), "must not touch missing profile dir");

        profile.write_root_file(
            SETTINGS_FILE,
            &json!({
                "version": 1,
                "search_engine": "naver",
                "custom_engines": [{
                    "keyword": "gh",
                    "name": "GitHub",
                    "url_template": "https://github.com/search?q={query}&secret=token#frag"
                }]
            }),
        );
        profile.write_naru_file(
            ADBLOCK_PREFS_FILE,
            &json!({
                "version": 1,
                "enabled": false,
                "custom_rules": ["||ads.example^"],
                "auto_update_hours": 12,
                "subscriptions": [{
                    "id": "easylist",
                    "name": "EasyList",
                    "url": "https://easylist.to/easylist/easylist.txt?token=hidden",
                    "enabled": true,
                    "builtin": true,
                    "last_updated_ms": 500,
                    "rule_count": 42
                }]
            })
            .to_string(),
        );
        profile.write_naru_file(
            TAB_SLEEP_PREFS_FILE,
            &json!({
                "version": 1,
                "enabled": true,
                "sleep_after_secs": 30,
                "exempt_hosts": ["Docs.Example.Com"]
            })
            .to_string(),
        );
        profile.write_naru_file(
            EXTENSIONS_FILE,
            &json!({
                "version": 1,
                "extensions": [{
                    "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "path": "C:\\Users\\secret_user\\my_ext",
                    "name": "Sample Ext",
                    "version": "1.2.3",
                    "description": "desc",
                    "enabled": true,
                    "pinned": true,
                    "user_shortcut": "Alt+Shift+E",
                    "added_at_ms": 100,
                    "source": "cws",
                    "managed_dir": "C:\\ProgramData\\secret_dir"
                }]
            })
            .to_string(),
        );
        profile.write_naru_file(SHORTCUTS_FILE, "{corrupt json");

        let (code, out, err) = profile.invoke(&["--json", "settings", "search"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("secret=token"));
        assert!(!out.contains("/search"));
        let search_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(search_json["search_engine"], "naver");
        assert_eq!(search_json["custom_engines"][0]["name"], "GitHub");
        assert_eq!(search_json["custom_engines"][0]["origin"], "https://github.com");
        assert_eq!(search_json["custom_engines"][0]["has_query_placeholder"], true);

        let (code, out, err) = profile.invoke(&["--json", "settings", "adblock"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("token=hidden"));
        assert!(!out.contains("easylist.txt"));
        let adblock_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(adblock_json["adblock"]["enabled"], false);
        assert_eq!(adblock_json["adblock"]["custom_rule_count"], 1);
        assert_eq!(adblock_json["adblock"]["subscriptions"][0]["url"], "https://easylist.to");

        let (code, out, err) = profile.invoke(&["--json", "settings", "tab-sleep"]);
        assert_eq!(code, 0, "{err}");
        let sleep_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            sleep_json["tab_sleep"]["sleep_after_secs"],
            tab_sleep::MIN_SLEEP_AFTER_SECS
        );

        let (code, out, err) = profile.invoke(&["--json", "settings", "extensions"]);
        assert_eq!(code, 0, "{err}");
        assert!(!out.contains("secret_user"));
        assert!(!out.contains("secret_dir"));
        let ext_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(ext_json["extensions"][0]["source"], "cws");

        let (code, out, err) = profile.invoke(&["--json", "settings", "shortcuts"]);
        assert_eq!(code, 0, "{err}");
        let sc_json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(sc_json["shortcuts"]["corrupt_preserved"], true);
        assert_eq!(sc_json["shortcuts"]["customized_count"], 0);

        let (code, out_txt, err_txt) = profile.invoke(&["settings", "shortcuts"]);
        assert_eq!(code, 0, "{err_txt}");
        assert!(out_txt.contains("손상된 shortcuts.json 보존됨"));

        let (code, sum_txt, sum_err) = profile.invoke(&["settings", "summary"]);
        assert_eq!(code, 0, "{sum_err}");
        assert!(sum_txt.contains("손상된 shortcuts.json 보존됨"));

        // Shared browser_settings parser rejects invalid custom engine credentials just like runtime.
        profile.write_root_file(
            SETTINGS_FILE,
            &json!({
                "version": 1,
                "search_engine": "naver",
                "custom_engines": [{
                    "keyword": "badcred",
                    "name": "Bad",
                    "url_template": "https://user:pw@github.com/search?q={query}"
                }]
            }),
        );
        let (code, _, _) = profile.invoke(&["--json", "settings", "search"]);
        assert_eq!(code, 1, "CLI must reject invalid credentials in custom engine");

        profile.write_root_file(
            SETTINGS_FILE,
            &json!({
                "version": 1,
                "search_engine": "naver",
                "custom_engines": [{
                    "keyword": "badbidi",
                    "name": "Git\u{202e}Hub",
                    "url_template": "https://github.com/search?q={query}"
                }]
            }),
        );
        let (code, _, _) = profile.invoke(&["--json", "settings", "search"]);
        assert_eq!(code, 1, "CLI must reject BiDi chars in custom engine name");

        let (code, _, _) = profile.invoke(&["settings", "unknown"]);
        assert_eq!(code, 2);
    }
}
