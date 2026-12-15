//! URL policy shared by agent scope filters, approvals, and browser guards
//! for each main-frame navigation hop of an armed tab.
//!
//! Ordinary cross-origin HTTP redirects are allowed.

use url::Url;

/// Host of Naru's internal API inside the CEF browser process.
const NARU_API_HOST: &str = "naru-api.localhost";
/// Host of the WebView2 shell (0.x).
const NARU_SHELL_HOST: &str = "naru.localhost";
/// Local port of the AI provider login callback.
const LOGIN_CALLBACK_PORT: u16 = 48730;
/// Local port and path of the OAuth callback of the MCP servers
/// (`crate::mcp_client`, Naru runtime specification).
const MCP_OAUTH_CALLBACK_PORT: u16 = 21421;
const MCP_OAUTH_CALLBACK_PATH: &str = "/mcp/oauth/callback";

pub fn allowed_agent_url(input: &str) -> bool {
    if crate::agent_contract::check_http_url(input).is_err() {
        return false;
    }
    let Ok(url) = Url::parse(input) else {
        return false;
    };
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
        }
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        _ => false,
    };
    let path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
    let path = path.trim_end_matches('/');
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    host != NARU_SHELL_HOST
        && host != NARU_API_HOST
        && !(local
            && (url.port() == Some(LOGIN_CALLBACK_PORT)
                || url.port() == Some(MCP_OAUTH_CALLBACK_PORT)
                || path.eq_ignore_ascii_case("/auth/callback")
                || path.eq_ignore_ascii_case("/oauth/callback")
                || path.eq_ignore_ascii_case(MCP_OAUTH_CALLBACK_PATH)))
}

/// The policy-checked URL in canonical form, or `None` when it is refused.
pub fn normalized_url(input: &str) -> Option<String> {
    if !allowed_agent_url(input) {
        return None;
    }
    Url::parse(input).ok().map(|url| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_web_and_loopback_test_pages_are_allowed() {
        for url in [
            "https://example.com/",
            "http://example.com/a?b#c",
            "http://127.0.0.1:47811/page",
            "http://localhost:3000/",
        ] {
            assert!(allowed_agent_url(url), "{url}");
        }
    }

    #[test]
    fn internal_hosts_login_callbacks_and_other_schemes_are_refused() {
        for url in [
            "https://naru-api.localhost/v1/state",
            "https://NARU-API.localhost./v1/command",
            "https://naru.localhost/shell.html",
            "http://127.0.0.1:48730/",
            "http://127.0.0.1:47811/auth/callback",
            "http://localhost:47811/oauth/callback/",
            "http://[::1]:47811/%61uth/callback",
            "http://127.0.0.1:21421/",
            "http://localhost:21421/mcp/oauth/callback?state=x&code=y",
            "http://127.0.0.1:47811/mcp/oauth/callback",
            "http://[::1]:47811/MCP/oauth/%63allback/",
            "chrome://settings/",
            "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/newtab.html",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "about:blank",
        ] {
            assert!(!allowed_agent_url(url), "{url}");
        }
    }

    #[test]
    fn callback_paths_are_refused_only_on_local_hosts() {
        assert!(allowed_agent_url("https://example.com/auth/callback"));
        assert!(allowed_agent_url("https://example.com/mcp/oauth/callback"));
        assert!(allowed_agent_url("https://example.com:21421/"));
    }

    #[test]
    fn normalization_keeps_only_allowed_urls() {
        assert_eq!(
            normalized_url("HTTP://Example.COM").as_deref(),
            Some("http://example.com/")
        );
        assert_eq!(normalized_url("https://naru-api.localhost/"), None);
    }
}
