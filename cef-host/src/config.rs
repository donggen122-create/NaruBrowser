use std::{path::PathBuf, sync::OnceLock};

/// Pinned by the `key` field of `extension/manifest.json`:
/// id = first 16 bytes of SHA-256(DER public key), each nibble mapped 0..f -> a..p.
pub const SHELL_EXTENSION_ID: &str = "gpeoaafiehpfjmacmkloaghjnndnfjok";
pub const API_HOST: &str = "naru-api.localhost";

#[derive(Debug)]
pub struct Config {
    pub profile_dir: PathBuf,
    pub shell_extension_dir: PathBuf,
    pub extra_extension_dirs: Vec<PathBuf>,
    pub start_url: String,
    /// Optional `--app=<https://...>` URL for PWA standalone app window mode (`Phase 2 P2-2`).
    pub app_url: Option<String>,
    /// The start address came from `--url=` and is not a new tab page: the
    /// user asked for that page, so session restore must not close its tab.
    pub url_given: bool,
    /// `--naru-import-from=<dir>`: the Naru 0.8 profile to import once
    /// (docs/CEF_C3_MIGRATION.md). A product argument, also in release builds.
    pub import_from: Option<PathBuf>,
    /// True when the profile already had a Chromium session file before this
    /// start, i.e. Chromium may restore tabs into the first window.
    pub had_previous_session: bool,
    pub fresh_profile: bool,
    /// Debug builds only: DevTools port on 127.0.0.1 (`--naru-debug-port`).
    pub debug_port: Option<u16>,
    /// Debug builds only: plain Chromium behaviour for before/after evidence.
    pub raw_chromium: bool,
    /// Debug builds only: dump every preference after startup.
    pub dump_prefs: bool,
    /// Debug builds only: do not wait for the built-in extension.
    pub no_wait: bool,
    /// Debug builds only: `--naru-debug-pref=<name>=<true|false|integer|text>`.
    pub debug_prefs: Vec<(String, String)>,
    /// Lines for the host log about arguments that were ignored.
    pub notes: Vec<String>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub fn set(config: Config) {
    let _ = CONFIG.set(config);
}

pub fn get() -> &'static Config {
    CONFIG.get().expect("config is only available in the browser process")
}

/// `None` in sub-processes (renderer, GPU, utility).
pub fn try_get() -> Option<&'static Config> {
    CONFIG.get()
}

/// Appends one line to `<profile>/naru-host.log` (and stderr).
pub fn host_log(line: &str) {
    use std::io::Write;
    eprintln!("naru-cef: {line}");
    let Some(config) = CONFIG.get() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config.profile_dir.join("naru-host.log"))
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn shell_origin() -> String {
    format!("chrome-extension://{SHELL_EXTENSION_ID}")
}

/// The built-in new tab page. Chromium opens it for chrome://newtab/ through the
/// `newtab_page_location_override` preference (see defaults.rs).
pub fn shell_new_tab_url() -> String {
    format!("chrome-extension://{SHELL_EXTENSION_ID}/newtab.html")
}

/// True for the addresses that all mean "a new tab page".
pub fn is_new_tab_url(url: &str) -> bool {
    url.is_empty() || url == "chrome://newtab/" || url == "chrome://new-tab-page/" || url == shell_new_tab_url()
}

/// A start address from the command line that may be opened in a tab. Empty
/// values and `javascript:` addresses are not; everything else goes through
/// the same navigation checks as an address typed by the user.
pub fn usable_start_url(url: &str) -> Option<&str> {
    let url = url.trim();
    let scheme = url.split(':').next().unwrap_or("");
    if url.is_empty() || scheme.eq_ignore_ascii_case("javascript") {
        None
    } else {
        Some(url)
    }
}

/// A `--app=<url>` target URL permitted for PWA standalone windows (`http://` or `https://` only).
pub fn usable_app_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    if let Some(host) = parsed.host_str() {
        let lower = host.trim_end_matches('.').to_ascii_lowercase();
        if lower == "naru-api.localhost"
            || lower.ends_with(".naru-api.localhost")
            || lower == "naru.localhost"
            || lower.ends_with(".naru.localhost")
        {
            return None;
        }
    }
    Some(parsed.to_string())
}

impl Config {
    pub fn from_env_args() -> Result<Self, String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let debug_build = cfg!(debug_assertions);
        let mut profile = None;
        let mut profile_flag_seen = false;
        let mut shell_dir = None;
        let mut extra = Vec::new();
        let mut start_url = String::from("chrome://newtab/");
        let mut app_url = None;
        let mut url_given = false;
        let mut import_from = None;
        let mut debug_port = None;
        let mut raw_chromium = false;
        let mut dump_prefs = false;
        let mut no_wait = false;
        let mut debug_prefs = Vec::new();
        let mut notes = Vec::new();

        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--profile" {
                profile_flag_seen = true;
                i += 1;
                profile = args.get(i).cloned();
            } else if let Some(value) = arg.strip_prefix("--profile=") {
                profile_flag_seen = true;
                profile = Some(value.to_string());
            } else if let Some(value) = arg.strip_prefix("--naru-extension=") {
                shell_dir = Some(PathBuf::from(value));
            } else if let Some(value) = arg.strip_prefix("--url=") {
                match usable_start_url(value) {
                    Some(url) => {
                        start_url = url.to_string();
                        url_given = !is_new_tab_url(url);
                    }
                    None => notes.push(String::from("ignored --url: empty or not an address that opens a page")),
                }
            } else if let Some(value) = arg.strip_prefix("--app=") {
                match usable_app_url(value) {
                    Some(url) => {
                        start_url = url.clone();
                        app_url = Some(url);
                        url_given = true;
                    }
                    None => notes.push(String::from("ignored --app: requires http/https URL")),
                }
            } else if let Some(value) = arg.strip_prefix("--naru-import-from=") {
                // Never a reason not to start: a bad value is logged and the
                // import step records why it refused a location.
                if value.is_empty() {
                    notes.push(String::from("ignored --naru-import-from: empty path"));
                } else {
                    import_from = Some(PathBuf::from(value));
                }
            } else if arg.starts_with("--naru-debug-") || arg.starts_with("--naru-extra-extensions=") {
                if !debug_build {
                    let name = arg.split('=').next().unwrap_or(arg);
                    notes.push(format!("ignored {name}: debug builds only"));
                } else if let Some(value) = arg.strip_prefix("--naru-debug-port=") {
                    let port = value
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port != 0)
                        .ok_or_else(|| format!("bad --naru-debug-port value: {value}"))?;
                    debug_port = Some(port);
                } else if arg == "--naru-debug-raw-chromium" {
                    raw_chromium = true;
                } else if arg == "--naru-debug-dump-prefs" {
                    dump_prefs = true;
                } else if arg == "--naru-debug-no-wait" {
                    no_wait = true;
                } else if let Some(value) = arg.strip_prefix("--naru-debug-pref=") {
                    let (name, value) = value
                        .split_once('=')
                        .ok_or_else(|| format!("--naru-debug-pref needs name=value: {value}"))?;
                    debug_prefs.push((name.to_string(), value.to_string()));
                } else if let Some(value) = arg.strip_prefix("--naru-extra-extensions=") {
                    extra.extend(value.split(',').filter(|s| !s.is_empty()).map(PathBuf::from));
                } else {
                    return Err(format!("unknown debug argument: {arg}"));
                }
            }
            i += 1;
        }

        let profile = resolve_profile_dir(
            profile_flag_seen,
            profile,
            naru_browser::profile_family::local_app_data(),
        )?;
        let profile_dir = absolute(profile)?;
        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("cannot create profile dir {}: {e}", profile_dir.display()))?;

        let shell_extension_dir = match shell_dir {
            Some(dir) => absolute(dir)?,
            None => {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                exe.parent().ok_or("exe has no parent dir")?.join("extension")
            }
        };
        if !shell_extension_dir.join("manifest.json").is_file() {
            return Err(format!(
                "built-in extension not found at {}",
                shell_extension_dir.display()
            ));
        }
        let extra_extension_dirs = extra.into_iter().map(absolute).collect::<Result<_, _>>()?;
        let import_from = import_from.map(|path| std::path::absolute(&path).unwrap_or(path));

        // Chromium keeps the last session in <profile>/Default/Sessions/Session_*.
        let had_previous_session = std::fs::read_dir(profile_dir.join("Default").join("Sessions"))
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry.file_name().to_string_lossy().starts_with("Session_")
                        && entry.metadata().map(|meta| meta.len() > 0).unwrap_or(false)
                })
            })
            .unwrap_or(false);

        let fresh_profile = import_from.is_none()
            && ["Default/Preferences", "Local State", "naru"]
                .iter()
                .all(|marker| matches!(profile_dir.join(marker).try_exists(), Ok(false)));
        Ok(Self {
            fresh_profile,
            profile_dir,
            shell_extension_dir,
            extra_extension_dirs,
            start_url,
            app_url,
            url_given,
            import_from,
            had_previous_session,
            debug_port,
            raw_chromium,
            dump_prefs,
            no_wait,
            debug_prefs,
            notes,
        })
    }
}

fn resolve_profile_dir(
    profile_flag_seen: bool,
    explicit: Option<String>,
    default_local_app_data: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if profile_flag_seen {
        let value = explicit
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "--profile <dir> is required".to_string())?;
        return Ok(PathBuf::from(value));
    }
    let local_app_data =
        default_local_app_data.ok_or_else(|| "--profile <dir> is required".to_string())?;
    Ok(naru_browser::profile_family::msi_default_profile(
        &local_app_data,
    ))
}

fn absolute(path: PathBuf) -> Result<PathBuf, String> {
    std::path::absolute(&path).map_err(|e| format!("bad path {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_tab_addresses_and_usable_start_urls() {
        assert!(is_new_tab_url("chrome://newtab/"));
        assert!(is_new_tab_url(&shell_new_tab_url()));
        assert!(!is_new_tab_url(&format!("{}/conversation.html", shell_origin())));
        assert_eq!(usable_start_url(" https://example.test/ "), Some("https://example.test/"));
        assert_eq!(usable_start_url("JavaScript:alert(1)"), None);
        assert_eq!(usable_start_url(""), None);
        assert_eq!(
            usable_app_url("https://app.example.com/inbox").as_deref(),
            Some("https://app.example.com/inbox")
        );
        assert_eq!(usable_app_url("file:///C:/secret.html"), None);
        assert_eq!(usable_app_url("javascript:alert(1)"), None);
        assert_eq!(usable_app_url("https://naru-api.localhost/v1/vault"), None);
        assert_eq!(usable_app_url("https://sub.naru-api.localhost./"), None);
        assert_eq!(usable_app_url("https://naru.localhost/frame-shell.html"), None);
        assert_eq!(usable_app_url("http://sub.naru.localhost/"), None);
    }

    #[test]
    fn default_profile_fallback_and_explicit_validation() {
        let local = PathBuf::from(r"C:\Users\TestUser\AppData\Local");
        assert_eq!(
            resolve_profile_dir(true, Some(r"  C:\Custom\Profile  ".into()), Some(local.clone()))
                .unwrap(),
            PathBuf::from(r"C:\Custom\Profile")
        );
        assert!(resolve_profile_dir(true, None, Some(local.clone())).is_err());
        assert!(resolve_profile_dir(true, Some(String::new()), Some(local.clone())).is_err());
        assert!(resolve_profile_dir(true, Some("   ".into()), Some(local.clone())).is_err());
        assert_eq!(
            resolve_profile_dir(false, None, Some(local)).unwrap(),
            PathBuf::from(r"C:\Users\TestUser\AppData\Local\NaruBrowser\Profile")
        );
        assert!(resolve_profile_dir(false, None, None).is_err());
    }
}
