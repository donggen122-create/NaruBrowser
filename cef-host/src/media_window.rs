//! Optional Windows playback surface. Only the host can supply the active tab URL.
//! It has no Naru bridge, browser automation, injected script, or access to CEF cookies.

#[cfg(windows)]
pub(crate) mod windows;

pub(crate) fn allows(raw: &str) -> bool {
    cfg!(windows)
        && naru_browser::agent_url_policy::allowed_agent_url(raw)
        && url::Url::parse(raw).ok().and_then(|u| {
            u.host_str().map(|host| {
                let host = host.trim_end_matches('.');
                !host.ends_with(".naru-api.localhost") && !host.ends_with(".naru.localhost")
            })
        }) == Some(true)
}

pub(crate) fn open(raw: &str) {
    if !allows(raw) {
        return;
    }
    #[cfg(windows)]
    windows::open(raw, &crate::config::get().profile_dir);
}

pub(crate) fn shutdown() {
    #[cfg(windows)]
    windows::shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_window_only_accepts_web_pages_and_preserves_media_links() {
        for bad in [
            "file:///C:/movie.mp4",
            "data:text/html,x",
            "chrome://settings/",
            "chrome-extension://abc/settings.html",
            "https://u:p@example.org/",
            "https://naru-api.localhost/v1/frame",
            "https://sub.naru-api.localhost./",
            "https://naru.localhost/",
            "http://localhost:48730/auth/callback",
            "http://127.0.0.1:21421/mcp/oauth/callback",
            "https://example.com/\n",
        ] {
            assert!(!allows(bad), "{bad:?}");
        }
        assert_eq!(
            allows("https://example.org/watch?v=123#t=20"),
            cfg!(windows)
        );
        assert_eq!(allows("http://127.0.0.1:8223/movie.mp4"), cfg!(windows));
    }
}
