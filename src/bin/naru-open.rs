//! `naru-open.exe`: the shell handoff of the Windows Default Apps registration.
//!
//! The per-user MSI registers this program, never `naru-cef.exe`, as the open
//! command of the `NaruBrowser.URL` (http, https) and `NaruBrowser.HTML`
//! (.htm, .html), `NaruBrowser.PDF` (.pdf) and `NaruBrowser.WebArchive` (.mht, .mhtml) ProgIDs: `"<install dir>\naru-open.exe" "%1"`. What Windows
//! hands over there comes from other programs and from web pages, so it must
//! never reach the host as a command-line flag. This program accepts exactly
//! one argument:
//!
//! - an absolute `http://` or `https://` address, or
//! - the absolute path of an existing local `.htm`, `.html`, `.pdf`, `.mht` or `.mhtml` file on a drive
//!   letter (no UNC, no `\\?\`, no `..`, no alternate data stream),
//!
//! and refuses everything else. The address is re-serialized by the `url`
//! crate (a `file:///` address for a file), so the value that reaches the host
//! starts with `http:`, `https:` or `file:` and holds no whitespace or control
//! characters. It then starts the `naru-cef.exe` next to this program, never
//! another executable and never through a command shell, with the fixed
//! current command-line contract and the default profile of the MSI shortcut:
//!
//! `naru-cef.exe "--profile=%LOCALAPPDATA%\NaruBrowser\Profile" "--url=<address>"`
//!
//! `%LOCALAPPDATA%` is the known folder (the same folder as the MSI's
//! `LocalAppDataFolder`), not the environment variable. It opens no profile
//! and no connection of its own and waits for nothing.
//!
//! The profile is that MSI default profile unless the user chose another
//! profile of the family on the profile page ("Windows 링크를 이 프로필에서
//! 열기"). The choice is an id in the family's `profiles.json`, resolved
//! read-only by `profile_family::windows_open_profile` (this program includes
//! that file as a module and nothing else of the library): it creates no
//! folder or file, takes no path from the file, and any missing, damaged,
//! locked, linked or unlisted choice gives the MSI default profile. Nothing
//! the caller passes selects the profile.
#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::ExitCode;

#[allow(dead_code)]
#[path = "../profile_family.rs"]
mod profile_family;

/// Longest address handed to the host (the Windows command line holds 32767
/// UTF-16 units in all; the profile path and the flags need the rest).
const MAX_URL_LEN: usize = 16 * 1024;
/// Longest local file path accepted.
const MAX_PATH_LEN: usize = 4096;
/// The host next to this program.
const HOST_EXE: &str = "naru-cef.exe";

#[derive(Debug, PartialEq, Eq)]
enum Reject {
    ArgumentCount,
    NotUnicode,
    TooLong,
    ControlCharacter,
    BadUrl,
    NotLocalAbsolutePath,
    NotDocumentFile,
    MissingFile,
}

/// The address to open for the arguments Windows passed (without the program
/// name). `is_file` tells whether a path names an existing regular file.
fn target_url<I>(args: I, is_file: impl Fn(&Path) -> bool) -> Result<String, Reject>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    let (Some(arg), None) = (args.next(), args.next()) else {
        return Err(Reject::ArgumentCount);
    };
    classify(&arg, is_file)
}

fn classify(arg: &OsStr, is_file: impl Fn(&Path) -> bool) -> Result<String, Reject> {
    let text = arg.to_str().ok_or(Reject::NotUnicode)?;
    if text.chars().any(|c| c.is_control()) {
        return Err(Reject::ControlCharacter);
    }
    if has_ascii_prefix(text, "http://") || has_ascii_prefix(text, "https://") {
        return web_url(text);
    }
    local_document_url(text, is_file)
}

fn has_ascii_prefix(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn web_url(text: &str) -> Result<String, Reject> {
    if text.len() > MAX_URL_LEN {
        return Err(Reject::TooLong);
    }
    // Whitespace inside an address is never something Windows passes for a
    // real link; the shell has already percent-encoded it.
    if text.chars().any(char::is_whitespace) {
        return Err(Reject::BadUrl);
    }
    let url = url::Url::parse(text).map_err(|_| Reject::BadUrl)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(Reject::BadUrl);
    }
    checked_serialization(url)
}

fn local_document_url(text: &str, is_file: impl Fn(&Path) -> bool) -> Result<String, Reject> {
    if text.len() > MAX_PATH_LEN {
        return Err(Reject::TooLong);
    }
    let path = Path::new(text);
    let mut components = path.components();
    // Exactly `X:` followed by the root: no UNC share, no `\\?\` or device
    // path, no drive-relative `X:name`.
    let local = matches!(components.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && matches!(components.next(), Some(Component::RootDir));
    if !local || !path.is_absolute() {
        return Err(Reject::NotLocalAbsolutePath);
    }
    // `..`/`.` segments (checked on the raw text: `components()` drops `.`),
    // empty segments and alternate data streams (`a.html:stream`).
    let odd_segment = text[3..].split(['\\', '/']).any(|s| s.is_empty() || s == "." || s == "..");
    if odd_segment || components.any(|c| !matches!(c, Component::Normal(_))) || text[2..].contains(':') {
        return Err(Reject::NotLocalAbsolutePath);
    }
    let document = path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ["htm", "html", "pdf", "mht", "mhtml"].iter().any(|allowed| ext.eq_ignore_ascii_case(allowed))
    });
    if !document {
        return Err(Reject::NotDocumentFile);
    }
    if !is_file(path) {
        return Err(Reject::MissingFile);
    }
    let url = url::Url::from_file_path(path).map_err(|()| Reject::NotLocalAbsolutePath)?;
    if url.scheme() != "file" {
        return Err(Reject::NotLocalAbsolutePath);
    }
    checked_serialization(url)
}

/// The serialized address: ASCII without spaces or control characters (the
/// `url` crate percent-encodes them), and still within the length limit.
fn checked_serialization(url: url::Url) -> Result<String, Reject> {
    let text = String::from(url);
    if text.len() > MAX_URL_LEN {
        return Err(Reject::TooLong);
    }
    if text.bytes().any(|b| b <= b' ' || b >= 0x7f) {
        return Err(Reject::BadUrl);
    }
    Ok(text)
}

/// The two arguments handed to the host, built from fixed prefixes. Each is
/// passed as one argument; `std::process::Command` quotes it.
fn host_args(profile: &Path, url: &str) -> [OsString; 2] {
    let mut profile_arg = OsString::from("--profile=");
    profile_arg.push(profile.as_os_str());
    [profile_arg, OsString::from(format!("--url={url}"))]
}

/// `%LOCALAPPDATA%\NaruBrowser\Profile`: the default profile of the MSI's
/// Start menu shortcut (`[LocalAppDataFolder]NaruBrowser\Profile`).
fn default_profile(local_app_data: &Path) -> PathBuf {
    profile_family::msi_default_profile(local_app_data)
}

/// The profile folder to open Windows links and documents in, for a given
/// `%LOCALAPPDATA%` (a fake one in tests): the chosen profile, else the MSI
/// default profile. Read-only.
fn profile_for_open(local_app_data: &Path) -> PathBuf {
    profile_family::windows_open_profile(&default_profile(local_app_data))
}

fn local_app_data() -> Option<PathBuf> {
    profile_family::local_app_data()
}

#[cfg(windows)]
fn show_error(message: &str) {
    use windows::{
        core::PCWSTR,
        Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK},
    };
    let text: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    let title: Vec<u16> = "Naru Browser".encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONWARNING);
    }
}

#[cfg(not(windows))]
fn show_error(message: &str) {
    eprintln!("{message}");
}

fn run() -> Result<(), &'static str> {
    let url = target_url(std::env::args_os().skip(1), Path::is_file)
        .map_err(|_| "나루 브라우저로 열 수 없는 주소나 파일입니다.\nhttp(s) 주소나 로컬 .htm/.html/.pdf/.mht/.mhtml 파일만 열 수 있습니다.")?;
    let exe = std::env::current_exe().map_err(|_| "나루 브라우저 위치를 찾지 못했습니다.")?;
    let dir = exe.parent().ok_or("나루 브라우저 위치를 찾지 못했습니다.")?;
    let host = dir.join(HOST_EXE);
    if !host.is_file() {
        return Err("나루 브라우저(naru-cef.exe)를 찾지 못했습니다. 다시 설치해 주세요.");
    }
    let profile = profile_for_open(&local_app_data().ok_or("사용자 로컬 앱 데이터 폴더를 찾지 못했습니다.")?);
    std::process::Command::new(&host)
        .args(host_args(&profile, &url))
        .current_dir(dir)
        .spawn()
        .map(drop)
        .map_err(|_| "나루 브라우저를 시작하지 못했습니다.")
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            show_error(message);
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(arg: &str) -> Result<String, Reject> {
        target_url([OsString::from(arg)], |_| true)
    }

    #[test]
    fn web_addresses_are_reserialized() {
        assert_eq!(one("https://example.com").unwrap(), "https://example.com/");
        assert_eq!(one("HTTP://Example.COM/a?b=c#d").unwrap(), "http://example.com/a?b=c#d");
        assert_eq!(one("https://example.com/--profile=x").unwrap(), "https://example.com/--profile=x");
        assert_eq!(one("https://example.com/\"a\"").unwrap(), "https://example.com/%22a%22");
        assert_eq!(one("https://bücher.example/").unwrap(), "https://xn--bcher-kva.example/");
        assert_eq!(one("https://example.com/한").unwrap(), "https://example.com/%ED%95%9C");
    }

    #[test]
    fn non_web_addresses_and_flags_are_refused() {
        for bad in [
            "",
            "--profile=C:\\x",
            "--url=https://example.com",
            "-flag",
            "/flag",
            "javascript:alert(1)",
            "file:///C:/a.html",
            "ftp://example.com/",
            "chrome://settings",
            "data:text/html,x",
            "mailto:a@example.com",
            "http://",
            "http://:80/",
            "https:example.com",
            " https://example.com",
            "https://example.com/a b",
            "https://example.com/\" --renderer-cmd-prefix=calc",
            "https://example.com/\ta",
            "https://example.com/\u{7f}",
            "example.com",
        ] {
            assert!(one(bad).is_err(), "accepted {bad:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(one(&long), Err(Reject::TooLong));
    }

    #[test]
    fn exactly_one_argument() {
        assert_eq!(target_url(Vec::<OsString>::new(), |_| true), Err(Reject::ArgumentCount));
        assert_eq!(
            target_url(["https://a.example/".into(), "--profile=C:\\x".into()], |_| true),
            Err(Reject::ArgumentCount)
        );
    }

    #[cfg(windows)]
    #[test]
    fn local_html_files() {
        assert_eq!(one("C:\\Users\\Me\\page.html").unwrap(), "file:///C:/Users/Me/page.html");
        assert_eq!(one("D:\\나루 시험\\a b.HTM").unwrap(), "file:///D:/%EB%82%98%EB%A3%A8%20%EC%8B%9C%ED%97%98/a%20b.HTM");
        assert_eq!(one("C:/x/y.htm").unwrap(), "file:///C:/x/y.htm");
        assert_eq!(one("C:\\Users\\Me\\doc.pdf").unwrap(), "file:///C:/Users/Me/doc.pdf");
        assert_eq!(
            one("D:\\나루 시험\\한글 문서.PDF").unwrap(),
            "file:///D:/%EB%82%98%EB%A3%A8%20%EC%8B%9C%ED%97%98/%ED%95%9C%EA%B8%80%20%EB%AC%B8%EC%84%9C.PDF"
        );
        assert_eq!(one("C:\\Users\\Me\\saved.mhtml").unwrap(), "file:///C:/Users/Me/saved.mhtml");
        assert_eq!(
            one("D:\\나루 시험\\한글 문서.MHT").unwrap(),
            "file:///D:/%EB%82%98%EB%A3%A8%20%EC%8B%9C%ED%97%98/%ED%95%9C%EA%B8%80%20%EB%AC%B8%EC%84%9C.MHT"
        );
        assert_eq!(one("D:\\a b\\Saved.MHtml").unwrap(), "file:///D:/a%20b/Saved.MHtml");
        for bad in [
            "C:\\a.mht:stream",
            "C:\\a.mhtml.exe",
            "C:\\a.mhtm",
            "C:\\a\\..\\a.mhtml",
            "\\\\server\\share\\a.mht",
            "page.html",
            "C:page.html",
            "\\page.html",
            "\\\\server\\share\\page.html",
            "\\\\?\\C:\\page.html",
            "\\\\.\\C:\\page.html",
            "C:\\a\\..\\page.html",
            "C:\\a\\.\\page.html",
            "C:\\page.html:stream",
            "C:\\page.exe",
            "C:\\page.html.exe",
            "C:\\page.svg",
            "\\\\server\\share\\doc.pdf",
            "C:\\a\\..\\doc.pdf",
            "C:\\doc.pdf:stream",
            "C:\\doc.pdf.exe",
            "C:\\doc.pdfx",
            "C:\\page",
            "C:\\",
        ] {
            assert!(one(bad).is_err(), "accepted {bad:?}");
        }
        let missing = target_url([OsString::from("C:\\none.html")], |_| false);
        assert_eq!(missing, Err(Reject::MissingFile));
        let missing_mht = target_url([OsString::from("C:\\none.mhtml")], |_| false);
        assert_eq!(missing_mht, Err(Reject::MissingFile));
        let missing_pdf = target_url([OsString::from("C:\\none.pdf")], |_| false);
        assert_eq!(missing_pdf, Err(Reject::MissingFile));
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        let lone = OsString::from_wide(&[0x68, 0x74, 0xD800]);
        assert_eq!(target_url([lone], |_| true), Err(Reject::NotUnicode));
    }

    struct Fake(PathBuf);

    impl Fake {
        /// A fake `%LOCALAPPDATA%` with the MSI default profile folder.
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("naru-open-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("NaruBrowser").join("Profile")).unwrap();
            Self(root)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_resolves_the_chosen_profile_and_falls_back_to_the_msi_one() {
        let fake = Fake::new("resolve");
        let default = default_profile(&fake.0);
        // No family, no preference: the MSI profile, and nothing is made.
        assert_eq!(profile_for_open(&fake.0), default);
        assert_eq!(std::fs::read_dir(fake.0.join("NaruBrowser")).unwrap().count(), 1);

        let id = "p0123456789abc0";
        let family = fake.0.join("NaruBrowser").join("Profile.profiles");
        std::fs::create_dir_all(family.join(id)).unwrap();
        std::fs::write(family.join("profiles.lock"), "").unwrap();
        let list = |windows_open: &str| {
            format!(r#"{{"version":1,"profiles":[{{"id":"{id}","name":"업무","created_ms":1}}]{windows_open}}}"#)
        };
        std::fs::write(family.join("profiles.json"), list("")).unwrap();
        assert_eq!(profile_for_open(&fake.0), default, "an old list without the field");
        std::fs::write(family.join("profiles.json"), list(&format!(r#","windows_open":"{id}""#))).unwrap();
        assert_eq!(profile_for_open(&fake.0), family.join(id));
        for bad in [r#","windows_open":"..""#, r#","windows_open":"p00000000000000""#, r#","windows_open":5"#, ",\"windows_open\":\"C:\\\\x\""] {
            std::fs::write(family.join("profiles.json"), list(bad)).unwrap();
            assert_eq!(profile_for_open(&fake.0), default, "{bad}");
        }
        std::fs::write(family.join("profiles.json"), "{broken").unwrap();
        assert_eq!(profile_for_open(&fake.0), default);
    }

    #[test]
    fn the_chosen_profile_reaches_the_host_only_through_the_fixed_arguments() {
        let fake = Fake::new("args");
        let id = "p0123456789abc0";
        let family = fake.0.join("NaruBrowser").join("Profile.profiles");
        std::fs::create_dir_all(family.join(id)).unwrap();
        std::fs::write(family.join("profiles.lock"), "").unwrap();
        std::fs::write(
            family.join("profiles.json"),
            format!(r#"{{"version":1,"profiles":[{{"id":"{id}","name":"업무","created_ms":1}}],"windows_open":"{id}"}}"#),
        )
        .unwrap();
        let url = target_url([OsString::from("https://example.com/--profile=x")], |_| true).unwrap();
        let [p, u] = host_args(&profile_for_open(&fake.0), &url);
        let expected = format!("--profile={}", family.join(id).display());
        assert_eq!(p, OsString::from(expected));
        assert_eq!(u, OsString::from("--url=https://example.com/--profile=x"));
        // A caller still cannot pass a profile or a second argument.
        assert_eq!(
            target_url([OsString::from("https://a.example/"), OsString::from(format!("--profile={}", family.join(id).display()))], |_| true),
            Err(Reject::ArgumentCount)
        );
        assert!(one(&format!("--profile={}", family.join(id).display())).is_err());
    }

    #[test]
    fn host_arguments_use_the_fixed_contract() {
        let profile = default_profile(Path::new("C:\\Users\\Me\\AppData\\Local"));
        let [p, u] = host_args(&profile, "https://example.com/");
        assert_eq!(p, OsString::from("--profile=C:\\Users\\Me\\AppData\\Local\\NaruBrowser\\Profile"));
        assert_eq!(u, OsString::from("--url=https://example.com/"));
    }
}
