//! The settings of an MCP server (the specification, 1.2 and 1.3) and the
//! rule for the addresses Naru talks to (3.13).
//!
//! A server is known by its name. It is either a command (`stdio`) or an
//! address (`streamable-http`) with one of three kinds of authentication:
//! `auto` (OAuth), `none`, or `headers` the user typed. The values of
//! environment variables and headers are kept apart from the settings: Naru
//! seals them, see [`super::store`].

use reqwest::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use std::collections::BTreeMap;
use url::Url;

/// A name is 1 to 32 of `[A-Za-z0-9_-]`: it becomes part of the tool names.
pub const MAX_NAME_CHARS: usize = 32;
/// Longest client secret the save command takes.
pub const MAX_CLIENT_SECRET_CHARS: usize = 10_000;

pub(super) const NAME_BAD: &str =
    "서버 이름은 영문자, 숫자, 밑줄(_), 붙임표(-)로 1~32자까지 쓸 수 있습니다.";
pub(super) const COMMAND_EMPTY: &str = "실행할 명령을 입력하세요.";
pub(super) const COMMAND_BAD: &str = "명령에 쓸 수 없는 문자가 있습니다.";
pub(super) const ENV_BAD: &str = "환경 변수는 한 줄에 NAME=value 하나씩 적으세요.";
pub(super) const HEADER_BAD: &str = "헤더는 한 줄에 NAME=value 하나씩 적으세요.";
pub(super) const URL_BAD: &str = "MCP 서버 주소가 올바르지 않습니다.";
pub(super) const HTTPS_REQUIRED: &str = "원격 MCP·OAuth 주소는 HTTPS여야 합니다.";
pub(super) const SECRET_TOO_LONG: &str = "Client Secret은 10,000자까지 쓸 수 있습니다.";

/// A secret value on its way in. It is not printed with the command that
/// carries it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// The values of a server's environment variables or headers, by name.
pub(super) type Values = BTreeMap<String, String>;

// ---------------------------------------------------------------- names

pub(super) fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `name`, or `name_2`, `name_3`, ... when it is taken; never longer than
/// 32 characters.
pub(super) fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let base: String = name.chars().take(MAX_NAME_CHARS).collect();
    if !taken(&base) {
        return base;
    }
    (2u64..)
        .map(|n| {
            let suffix = format!("_{n}");
            let kept: String = base
                .chars()
                .take(MAX_NAME_CHARS.saturating_sub(suffix.len()))
                .collect();
            format!("{kept}{suffix}")
        })
        .find(|candidate| !taken(candidate))
        .expect("a free name exists")
}

/// A name of the earlier store as one this rule accepts.
pub(super) fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME_CHARS)
        .collect();
    if cleaned.chars().all(|c| c == '_') {
        "server".into()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------- command line

/// Splits a command line the way a shell does: quotes (`'`, `"`) group, a
/// backslash escapes a quote or a blank and is an ordinary character
/// anywhere else, so Windows paths stay as they are.
pub(super) fn parse_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    // An empty quoted text is a token too.
    let mut started = false;
    for (index, &c) in chars.iter().enumerate() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        let next = chars.get(index + 1).copied();
        if c == '\\'
            && quote != Some('\'')
            && next.is_some_and(|next| next == '\'' || next == '"' || next.is_whitespace())
        {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(open) = quote {
            if c == open {
                quote = None;
            } else {
                current.push(c);
            }
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            started = true;
            continue;
        }
        if c.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut current));
            }
            current.clear();
            started = false;
            continue;
        }
        current.push(c);
        started = true;
    }
    if escaped {
        current.push('\\');
    }
    if started {
        tokens.push(current);
    }
    tokens
}

/// One line that [`parse_command_line`] splits into `command` and `args`
/// again.
pub(super) fn join_command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .map(|token| {
            let plain = !token.is_empty()
                && !token
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'));
            if plain {
                token.to_owned()
            } else {
                format!("'{}'", token.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------- addresses

/// The hosts that count as this computer.
pub(super) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if matches!(host, "localhost" | "0.0.0.0" | "::1" | "::") || host.ends_with(".localhost") {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts[0] == "127"
        && parts[1..].iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The rule for every address of an MCP server and of its OAuth endpoints:
/// `https`, or `http` to this computer.
pub(super) fn secure_url(url: &Url) -> bool {
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => url.host_str().is_some_and(is_loopback_host),
        _ => false,
    }
}

/// The address without its fragment and without the slashes at its end; two
/// spellings of one address give the same text.
pub(super) fn normalize_url(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    if url.path() != "/" {
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
    }
    url.to_string()
}

// ---------------------------------------------------------------- stored

/// How Naru authenticates to an HTTP server. The values of `Headers` are
/// kept apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Auth {
    /// OAuth: a registered client when `client_id` is set, a dynamically
    /// registered one otherwise.
    Auto {
        client_id: Option<String>,
    },
    None,
    Headers {
        names: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env_names: Vec<String>,
    },
    Http {
        url: String,
        auth: Auth,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Server {
    pub enabled: bool,
    pub transport: Transport,
}

impl Server {
    /// Only these servers get an OAuth provider (the specification, 3.1).
    pub(super) fn is_oauth(&self) -> bool {
        matches!(
            &self.transport,
            Transport::Http {
                auth: Auth::Auto { .. },
                ..
            }
        )
    }

    pub(super) fn url(&self) -> Option<&str> {
        match &self.transport {
            Transport::Http { url, .. } => Some(url),
            Transport::Stdio { .. } => None,
        }
    }

    pub(super) fn client_id(&self) -> Option<&str> {
        match &self.transport {
            Transport::Http {
                auth: Auth::Auto { client_id },
                ..
            } => client_id.as_deref(),
            _ => None,
        }
    }

    /// The names of the values kept apart: environment variables or headers.
    #[cfg(test)]
    pub(super) fn value_names(&self) -> &[String] {
        match &self.transport {
            Transport::Stdio { env_names, .. } => env_names,
            Transport::Http {
                auth: Auth::Headers { names },
                ..
            } => names,
            Transport::Http { .. } => &[],
        }
    }

    pub(super) fn value_names_mut(&mut self) -> Option<&mut Vec<String>> {
        match &mut self.transport {
            Transport::Stdio { env_names, .. } => Some(env_names),
            Transport::Http {
                auth: Auth::Headers { names },
                ..
            } => Some(names),
            Transport::Http { .. } => None,
        }
    }

    /// The command as one line, as the edit form shows it.
    pub(super) fn command_line(&self) -> Option<String> {
        match &self.transport {
            Transport::Stdio { command, args, .. } => Some(join_command_line(command, args)),
            Transport::Http { .. } => None,
        }
    }
}

// ---------------------------------------------------------------- input

/// A server as a command carries it (`ai_mcp_save`, `ai_mcp_test`), with the
/// value of every environment variable or header.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerInput {
    #[serde(default)]
    enabled: Option<bool>,
    transport: TransportInput,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum TransportInput {
    #[serde(rename = "stdio")]
    Stdio {
        command_line: String,
        #[serde(default)]
        env: BTreeMap<String, Secret>,
    },
    #[serde(rename = "streamable-http")]
    Http {
        url: String,
        /// Left out: `auto`.
        #[serde(default)]
        auth: Option<AuthInput>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum AuthInput {
    Auto {
        #[serde(default)]
        client_id: Option<String>,
        /// Part of the state's view of a server; a page may send it back.
        #[serde(default, rename = "has_client_secret")]
        _has_client_secret: Option<bool>,
    },
    None {},
    Headers {
        #[serde(default)]
        headers: BTreeMap<String, Secret>,
    },
}

/// The names and values of environment variables (`header` false) or
/// headers, checked.
fn clean_values(
    entries: BTreeMap<String, Secret>,
    header: bool,
) -> Result<(Vec<String>, Values), String> {
    let problem = if header { HEADER_BAD } else { ENV_BAD };
    let mut values = Values::new();
    for (name, value) in entries {
        let name = name.trim();
        let value = value.expose();
        let fits = if header {
            HeaderName::from_bytes(name.as_bytes()).is_ok() && HeaderValue::from_str(value).is_ok()
        } else {
            !name.is_empty()
                && !name.contains(['=', '\0'])
                && !name.chars().any(char::is_control)
                && !value.contains('\0')
        };
        if !fits {
            return Err(problem.into());
        }
        values.insert(name.to_owned(), value.to_owned());
    }
    Ok((values.keys().cloned().collect(), values))
}

impl ServerInput {
    /// The server as it is stored and its values, or why it is refused.
    /// `enabled` of a command that does not say: `fallback_enabled`.
    pub(super) fn normalize(self, fallback_enabled: bool) -> Result<(Server, Values), String> {
        let enabled = self.enabled.unwrap_or(fallback_enabled);
        let (transport, values) = match self.transport {
            TransportInput::Stdio { command_line, env } => {
                let mut tokens = parse_command_line(&command_line).into_iter();
                let command = tokens.next().unwrap_or_default().trim().to_owned();
                let args: Vec<String> = tokens.collect();
                if command.is_empty() {
                    return Err(COMMAND_EMPTY.into());
                }
                if std::iter::once(&command)
                    .chain(&args)
                    .any(|token| token.contains('\0'))
                {
                    return Err(COMMAND_BAD.into());
                }
                let (env_names, values) = clean_values(env, false)?;
                (
                    Transport::Stdio {
                        command,
                        args,
                        env_names,
                    },
                    values,
                )
            }
            TransportInput::Http { url, auth } => {
                let url = url.trim().to_owned();
                let parsed = Url::parse(&url).map_err(|_| URL_BAD)?;
                if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                    return Err(URL_BAD.into());
                }
                if !secure_url(&parsed) {
                    return Err(HTTPS_REQUIRED.into());
                }
                let (auth, values) = match auth {
                    None => (Auth::Auto { client_id: None }, Values::new()),
                    Some(AuthInput::Auto { client_id, .. }) => (
                        Auth::Auto {
                            client_id: client_id
                                .map(|id| id.trim().to_owned())
                                .filter(|id| !id.is_empty()),
                        },
                        Values::new(),
                    ),
                    Some(AuthInput::None {}) => (Auth::None, Values::new()),
                    Some(AuthInput::Headers { headers }) => {
                        let (names, values) = clean_values(headers, true)?;
                        (Auth::Headers { names }, values)
                    }
                };
                (Transport::Http { url, auth }, values)
            }
        };
        Ok((Server { enabled, transport }, values))
    }
}

/// The client secret of a save command as it is stored, without the blanks
/// around it: `None` deletes the stored one.
pub(super) fn clean_client_secret(secret: &Secret) -> Result<Option<String>, String> {
    let text = secret.expose();
    if text.chars().count() > MAX_CLIENT_SECRET_CHARS {
        return Err(SECRET_TOO_LONG.into());
    }
    let text = text.trim();
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn input(value: Value) -> ServerInput {
        serde_json::from_value(value).unwrap()
    }

    fn normalized(value: Value) -> Result<(Server, Values), String> {
        input(value).normalize(true)
    }

    #[test]
    fn a_name_is_1_to_32_letters_digits_underscores_and_hyphens() {
        for good in ["a", "Granola", "my_server-2", &"x".repeat(32)] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "파일", "a b", "a.b", "a/b", &"x".repeat(33)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number_within_32_characters() {
        let taken = ["Granola", "Granola_2", &"x".repeat(32)];
        let is_taken = |name: &str| taken.contains(&name);
        assert_eq!(unique_name("Figma", is_taken), "Figma");
        assert_eq!(unique_name("Granola", is_taken), "Granola_3");
        // The number replaces the end of a name that is already 32 long.
        assert_eq!(
            unique_name(&"x".repeat(40), is_taken),
            format!("{}_2", "x".repeat(30))
        );
        assert_eq!(sanitize_name(" 파일 서버 "), "server");
        assert_eq!(sanitize_name("my server/2"), "my_server_2");
        assert_eq!(sanitize_name(&"a".repeat(50)).len(), 32);
    }

    #[test]
    fn a_command_line_is_split_like_a_shell_and_joined_back() {
        let parse = |line: &str| parse_command_line(line);
        assert_eq!(
            parse("npx -y @example/mcp-server"),
            ["npx", "-y", "@example/mcp-server"]
        );
        assert_eq!(parse("  uvx   blender-mcp  "), ["uvx", "blender-mcp"]);
        assert_eq!(
            parse(r#""C:\Program Files\nodejs\npx.cmd" -y 'a b' c\ d"#),
            [r"C:\Program Files\nodejs\npx.cmd", "-y", "a b", "c d"]
        );
        // A backslash is only an escape before a quote or a blank.
        assert_eq!(
            parse(r"C:\tools\server.exe --dir C:\data\"),
            [r"C:\tools\server.exe", "--dir", r"C:\data\"]
        );
        assert_eq!(
            parse(r#"say \"hi\" 'it'\''s' """#),
            ["say", "\"hi\"", "it's", ""]
        );
        // Between single quotes a backslash is never an escape: the second
        // quote closes the text.
        assert_eq!(parse(r"'single \' stays"), [r"single \", "stays"]);
        assert_eq!(parse(r#"'a "b" c' "d 'e'""#), ["a \"b\" c", "d 'e'"]);
        // A quote that is never closed takes the rest of the line.
        assert_eq!(parse("npx 'a b"), ["npx", "a b"]);
        assert_eq!(parse(r"last\"), [r"last\"]);
        assert!(parse("   ").is_empty());

        for (command, args) in [
            ("uvx", vec!["blender-mcp"]),
            (
                r"C:\Program Files\node\npx.cmd",
                vec!["-y", "a b", "it's", "", r"C:\x\"],
            ),
            ("say", vec!["\"quoted\"", "tab\there"]),
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let line = join_command_line(command, &args);
            let mut tokens = parse_command_line(&line).into_iter();
            assert_eq!(tokens.next().as_deref(), Some(command), "{line}");
            assert_eq!(tokens.collect::<Vec<_>>(), args, "{line}");
        }
        assert_eq!(
            join_command_line("uvx", &["blender-mcp".to_owned()]),
            "uvx blender-mcp"
        );
        assert_eq!(
            join_command_line(r"C:\a b\x.exe", &["it's".to_owned()]),
            r"'C:\a b\x.exe' 'it'\''s'"
        );
    }

    #[test]
    fn only_https_and_this_computer_are_addresses_naru_talks_to() {
        for host in [
            "localhost",
            "LOCALHOST",
            "app.localhost",
            "0.0.0.0",
            "::1",
            "[::1]",
            "::",
            "127.0.0.1",
            "127.1.2.3",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "example.com",
            "localhost.example.com",
            "128.0.0.1",
            "127.0.0",
            "127.0.0.1.5",
            "192.168.0.5",
            "::2",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
        let secure = |text: &str| secure_url(&Url::parse(text).unwrap());
        for good in [
            "https://mcp.granola.ai/mcp",
            "http://127.0.0.1:3845/mcp",
            "http://127.9.9.9/",
            "http://localhost:3000/",
            "http://figma.localhost/mcp",
            "http://[::1]:3000/",
            "http://0.0.0.0:8080/",
        ] {
            assert!(secure(good), "{good}");
        }
        for bad in [
            "http://example.com/mcp",
            "http://192.168.0.5/",
            "ws://localhost/",
            "file:///C:/a",
        ] {
            assert!(!secure(bad), "{bad}");
        }
        let normal = |text: &str| normalize_url(&Url::parse(text).unwrap());
        assert_eq!(
            normal("https://MCP.Example.com/mcp//#top"),
            "https://mcp.example.com/mcp"
        );
        assert_eq!(
            normal("https://mcp.example.com"),
            "https://mcp.example.com/"
        );
        assert_eq!(
            normal("https://mcp.example.com/a/?b=c"),
            "https://mcp.example.com/a?b=c"
        );
    }

    #[test]
    fn a_server_is_normalized_from_what_the_form_sends() {
        let (server, values) = normalized(json!({"enabled": false, "transport": {
            "kind": "stdio", "command_line": " npx -y '@example/mcp server' ",
            "env": {" TOKEN ": "abc=def ", "MODE": ""}}}))
        .unwrap();
        assert_eq!(
            server,
            Server {
                enabled: false,
                transport: Transport::Stdio {
                    command: "npx".into(),
                    args: vec!["-y".into(), "@example/mcp server".into()],
                    env_names: vec!["MODE".into(), "TOKEN".into()],
                },
            }
        );
        assert_eq!(values["TOKEN"], "abc=def ");
        assert_eq!(values["MODE"], "");
        assert_eq!(
            server.command_line().as_deref(),
            Some("npx -y '@example/mcp server'")
        );
        assert!(!server.is_oauth() && server.url().is_none());

        // An address without a word about authentication is an OAuth server.
        let (server, values) = normalized(json!({"transport": {"kind": "streamable-http",
                "url": " https://mcp.granola.ai/mcp "}}))
        .unwrap();
        assert!(server.enabled && server.is_oauth() && values.is_empty());
        assert_eq!(server.url(), Some("https://mcp.granola.ai/mcp"));
        assert_eq!(server.client_id(), None);

        let (server, _) = normalized(json!({"transport": {"kind": "streamable-http",
            "url": "https://a.example/mcp",
            "auth": {"type": "auto", "client_id": "  my-client ", "has_client_secret": true}}}))
        .unwrap();
        assert_eq!(server.client_id(), Some("my-client"));
        let (server, _) = normalized(json!({"transport": {"kind": "streamable-http",
            "url": "https://a.example/mcp", "auth": {"type": "auto", "client_id": "  "}}}))
        .unwrap();
        assert_eq!(server.client_id(), None);

        let (server, values) = normalized(json!({"transport": {"kind": "streamable-http",
            "url": "http://127.0.0.1:3845/mcp", "auth": {"type": "none"}}}))
        .unwrap();
        assert!(!server.is_oauth() && values.is_empty());
        let (server, values) = normalized(json!({"transport": {"kind": "streamable-http",
            "url": "https://a.example/mcp",
            "auth": {"type": "headers", "headers": {"Authorization": "Bearer token"}}}}))
        .unwrap();
        assert_eq!(server.value_names(), ["Authorization"]);
        assert_eq!(values["Authorization"], "Bearer token");
        assert!(!server.is_oauth());
    }

    #[test]
    fn what_cannot_be_a_server_is_refused_with_the_reason() {
        let http = |url: &str| {
            normalized(json!({"transport": {"kind": "streamable-http", "url": url}})).unwrap_err()
        };
        assert_eq!(http("http://example.com/mcp"), HTTPS_REQUIRED);
        assert_eq!(http("http://192.168.0.5:3000/"), HTTPS_REQUIRED);
        assert_eq!(http("example.com/mcp"), URL_BAD);
        assert_eq!(http("file:///C:/a"), URL_BAD);
        assert_eq!(http(""), URL_BAD);
        let stdio = |line: &str, env: Value| {
            normalized(json!({"transport": {"kind": "stdio", "command_line": line, "env": env}}))
                .unwrap_err()
        };
        assert_eq!(stdio("   ", json!({})), COMMAND_EMPTY);
        assert_eq!(stdio("' '", json!({})), COMMAND_EMPTY);
        assert_eq!(stdio("a\0b", json!({})), COMMAND_BAD);
        assert_eq!(stdio("npx", json!({"": "x"})), ENV_BAD);
        assert_eq!(stdio("npx", json!({"A=B": "x"})), ENV_BAD);
        assert_eq!(
            normalized(json!({"transport": {"kind": "streamable-http",
                "url": "https://a.example/",
                "auth": {"type": "headers", "headers": {"bad name": "x"}}}}))
            .unwrap_err(),
            HEADER_BAD
        );
        assert_eq!(
            normalized(json!({"transport": {"kind": "streamable-http",
                "url": "https://a.example/",
                "auth": {"type": "headers", "headers": {"X-A": "line\r\nbreak"}}}}))
            .unwrap_err(),
            HEADER_BAD
        );
        // Shapes the commands do not know are not commands at all.
        for malformed in [
            json!({"transport": {"kind": "sse", "url": "https://a.example/"}}),
            json!({"transport": {"kind": "stdio", "command": "npx"}}),
            json!({"transport": {"kind": "stdio", "command_line": "npx", "cwd": "C:\\"}}),
            json!({"transport": {"kind": "streamable-http", "url": "https://a.example/",
                "auth": {"type": "basic"}}}),
            json!({"transport": {"kind": "streamable-http", "url": "https://a.example/",
                "auth": {"type": "none", "headers": {}}}}),
            json!({"enabled": "yes", "transport": {"kind": "stdio", "command_line": "npx"}}),
            json!({"id": "x", "transport": {"kind": "stdio", "command_line": "npx"}}),
        ] {
            assert!(
                serde_json::from_value::<ServerInput>(malformed.clone()).is_err(),
                "{malformed}"
            );
        }
        assert_eq!(
            clean_client_secret(&Secret("s".repeat(MAX_CLIENT_SECRET_CHARS + 1))).unwrap_err(),
            SECRET_TOO_LONG
        );
        assert_eq!(clean_client_secret(&Secret::from("  \t")).unwrap(), None);
        assert_eq!(
            clean_client_secret(&Secret::from(
                " keep me 
"
            ))
            .unwrap()
            .as_deref(),
            Some("keep me")
        );
        // A value is not printed with the command that carries it.
        let debug = format!(
            "{:?}",
            input(json!({"transport": {"kind": "stdio", "command_line": "npx",
                "env": {"TOKEN": "hunter2-value"}}}))
        );
        assert!(
            debug.contains("TOKEN") && !debug.contains("hunter2"),
            "{debug}"
        );
    }
}
