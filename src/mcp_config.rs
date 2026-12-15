//! The JSON text printed by `naru-cli mcp config` and copied by developer settings.

use serde_json::json;
use std::{collections::BTreeMap, path::Path};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientTarget {
    Generic,
    Claude,
    Codex,
    Cursor,
}

impl McpClientTarget {
    const CLIENTS: [(&'static str, Self); 4] = [
        ("generic", Self::Generic),
        ("claude", Self::Claude),
        ("codex", Self::Codex),
        ("cursor", Self::Cursor),
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        Self::CLIENTS
            .into_iter()
            .find_map(|(name, client)| (name == raw).then_some(client))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpProfileBinding<'a> {
    Profile(&'a str),
    Family(&'a str),
}

fn validate_path(raw: &str, label: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.chars().any(|ch| {
            ch.is_control()
                || matches!(ch.general_category(), GeneralCategory::Format)
                || matches!(
                    ch,
                    '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{206F}'
                        | '\u{FEFF}'
                        | '\u{061C}'
                        | '\u{180E}'
                )
        })
    {
        return Err(format!(
            "{label} 경로에 허용되지 않는 제어 문자 또는 방향 제어 문자가 포함되어 있습니다."
        ));
    }
    Ok(())
}

/// Returns compact JSON with the CLI's terminating LF. Paths are copied verbatim.
pub fn format_config(
    executable: &Path,
    profile: Option<&str>,
    client: McpClientTarget,
) -> Result<String, String> {
    format_config_with_binding(executable, profile.map(McpProfileBinding::Profile), client)
}

/// Returns compact JSON with the CLI's terminating LF for an explicit profile or family binding.
pub fn format_config_with_binding(
    executable: &Path,
    binding: Option<McpProfileBinding<'_>>,
    client: McpClientTarget,
) -> Result<String, String> {
    let command = executable
        .to_str()
        .ok_or("실행 파일 경로가 유효한 UTF-8 문자열이 아닙니다.")?;
    validate_path(command, "실행 파일")?;
    let args = match binding {
        Some(McpProfileBinding::Profile(path)) => {
            validate_path(path, "프로필")?;
            json!(["--profile", path, "mcp"])
        }
        Some(McpProfileBinding::Family(path)) => {
            validate_path(path, "프로필 모음")?;
            json!(["--profile-family", path, "mcp"])
        }
        None => json!(["mcp"]),
    };
    let key = match client {
        McpClientTarget::Codex => "mcp_servers",
        McpClientTarget::Generic | McpClientTarget::Claude | McpClientTarget::Cursor => {
            "mcpServers"
        }
    };
    let config = json!({(key): {"naru": {"command": command, "args": args}}});
    Ok(format!("{config}\n"))
}

/// Returns the four CLI outputs keyed by the client names used in developer settings.
pub fn all_configs(
    executable: &Path,
    profile: Option<&str>,
) -> Result<BTreeMap<&'static str, String>, String> {
    all_configs_with_binding(executable, profile.map(McpProfileBinding::Profile))
}

/// Returns the four CLI outputs keyed by the client names used in developer settings for a binding.
pub fn all_configs_with_binding(
    executable: &Path,
    binding: Option<McpProfileBinding<'_>>,
) -> Result<BTreeMap<&'static str, String>, String> {
    McpClientTarget::CLIENTS
        .into_iter()
        .map(|(name, client)| {
            Ok((
                name,
                format_config_with_binding(executable, binding, client)?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_clients_match_cli_json_bytes_with_and_without_profile() {
        let exe = Path::new(r"C:\나루 앱\naru-cli.exe");
        for (profile, args) in [
            (None, r#"["mcp"]"#),
            (
                Some(r"C:\내 프로필"),
                r#"["--profile","C:\\내 프로필","mcp"]"#,
            ),
        ] {
            let configs = all_configs(exe, profile).unwrap();
            assert_eq!(configs.len(), 4);
            for (name, key) in [
                ("generic", "mcpServers"),
                ("claude", "mcpServers"),
                ("codex", "mcp_servers"),
                ("cursor", "mcpServers"),
            ] {
                let expected = format!(
                    r#"{{"{key}":{{"naru":{{"args":{args},"command":"C:\\나루 앱\\naru-cli.exe"}}}}}}"#
                ) + "\n";
                assert_eq!(configs[name].as_bytes(), expected.as_bytes());
            }
        }
    }

    #[test]
    fn rejects_unsafe_executable_and_profile_text() {
        for invalid in ["", "a\nb", "a\u{202e}b", "a\u{2065}b", "a\u{ad}b"] {
            assert!(all_configs(Path::new(invalid), None).is_err());
            assert!(all_configs(Path::new("naru-cli"), Some(invalid)).is_err());
            assert!(all_configs_with_binding(
                Path::new("naru-cli"),
                Some(McpProfileBinding::Family(invalid))
            )
            .is_err());
        }
    }

    #[test]
    fn family_binding_emits_profile_family_flag_for_all_clients() {
        let exe = Path::new(r"C:\나루 앱\naru-cli.exe");
        let family = r"D:\나루 데이터\Profile";
        let configs =
            all_configs_with_binding(exe, Some(McpProfileBinding::Family(family))).unwrap();
        assert_eq!(configs.len(), 4);
        let args = r#"["--profile-family","D:\\나루 데이터\\Profile","mcp"]"#;
        for (name, key) in [
            ("generic", "mcpServers"),
            ("claude", "mcpServers"),
            ("codex", "mcp_servers"),
            ("cursor", "mcpServers"),
        ] {
            let expected = format!(
                r#"{{"{key}":{{"naru":{{"args":{args},"command":"C:\\나루 앱\\naru-cli.exe"}}}}}}"#
            ) + "\n";
            assert_eq!(configs[name].as_bytes(), expected.as_bytes());
        }
    }
}
