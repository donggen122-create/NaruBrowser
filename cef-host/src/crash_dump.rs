//! Local-only crash minidump collector and scrubbed panic breadcrumb writer.
//!
//! Security boundaries:
//! - Never transmits crash data over the network.
//! - Uses `MiniDumpNormal` (stack/threads/modules only; zero heap dump) so
//!   DPAPI/Vault/BYOK secrets in process memory are never written to disk.
//! - Rejects symlinks and Windows reparse points at every directory/file layer.
//! - Scrubs API keys / auth tokens / control characters from panic breadcrumbs
//!   and caps each breadcrumb at 4,096 UTF-8 bytes.
//! - Keeps at most [`MAX_CRASH_ARTIFACTS`] crash artifacts per profile.

use std::fs::{self, Metadata, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config;

pub const MAX_CRASH_ARTIFACTS: usize = 5;
const MAX_PANIC_BREADCRUMB_BYTES: usize = 4096;

static CRASH_DIR: OnceLock<PathBuf> = OnceLock::new();
static PANIC_HOOK_ONCE: Once = Once::new();
static EXCEPTION_FILTER_ONCE: Once = Once::new();
static DUMP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static LAST_STAMP_MS: AtomicU64 = AtomicU64::new(0);

fn unix_ms_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn next_monotonic_ms() -> u64 {
    let now = u64::try_from(unix_ms_now()).unwrap_or(u64::MAX);
    let mut prev = LAST_STAMP_MS.load(Ordering::Relaxed);
    loop {
        let next = if now > prev { now } else { prev.saturating_add(1) };
        match LAST_STAMP_MS.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(observed) => prev = observed,
        }
    }
}

fn is_reparse_or_symlink(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn has_reparse_point(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    is_reparse_or_symlink(&meta)
}

fn validate_existing_real_dir(dir: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| format!("{label} metadata unavailable ({}): {e}", dir.display()))?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(format!(
            "refusing non-directory or symlink/reparse {label}: {}",
            dir.display()
        ));
    }
    Ok(())
}

fn ensure_real_subdir(dir: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                return Err(format!(
                    "refusing symlink/reparse or non-directory {label}: {}",
                    dir.display()
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs::create_dir(dir)
                .map_err(|e| format!("failed to create {label} ({}): {e}", dir.display()))?;
            validate_existing_real_dir(dir, label)
        }
        Err(err) => Err(format!(
            "cannot inspect {label} ({}): {err}",
            dir.display()
        )),
    }
}

fn prepare_crash_dir(profile_dir: &Path) -> Result<PathBuf, String> {
    validate_existing_real_dir(profile_dir, "profile_dir")?;
    let naru_dir = profile_dir.join("naru");
    ensure_real_subdir(&naru_dir, "naru")?;
    let crash_dir = naru_dir.join("crashdumps");
    ensure_real_subdir(&crash_dir, "crashdumps")?;
    Ok(crash_dir)
}

fn open_new_regular_file(path: &Path) -> std::io::Result<fs::File> {
    if has_reparse_point(path) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "refusing symlink or reparse point crash artifact",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

fn is_crash_artifact_name(name: &str) -> bool {
    (name.starts_with("naru-crash-") && name.ends_with(".dmp"))
        || (name.starts_with("naru-panic-") && name.ends_with(".txt"))
}

fn is_boundary_before(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn consume_token_bytes(rest: &str) -> usize {
    let mut len = 0usize;
    for ch in rest.chars() {
        if is_token_char(ch) {
            len += ch.len_utf8();
        } else {
            break;
        }
    }
    len
}

fn consume_bearer_token_bytes(rest: &str) -> Option<(usize, usize)> {
    let mut ws = 0usize;
    for ch in rest.chars() {
        if ch == ' ' || ch == '\t' {
            ws += ch.len_utf8();
        } else {
            break;
        }
    }
    if ws == 0 {
        return None;
    }
    let after_ws = &rest[ws..];
    let mut tok = 0usize;
    for ch in after_ws.chars() {
        if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}') {
            break;
        }
        tok += ch.len_utf8();
    }
    if tok == 0 {
        None
    } else {
        Some((ws, tok))
    }
}

/// Scrubs sensitive credentials/tokens and control characters from panic text,
/// capping the output at 4,096 UTF-8 bytes on a valid character boundary.
pub fn scrub_panic_text(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .filter(|&c| !c.is_ascii_control() || c == '\n' || c == '\t')
        .collect();

    let mut out = String::with_capacity(sanitized.len().min(MAX_PANIC_BREADCRUMB_BYTES));
    let mut i = 0usize;
    let mut prev: Option<char> = None;

    while i < sanitized.len() {
        let rest = &sanitized[i..];
        let boundary = is_boundary_before(prev);

        if boundary
            && rest
                .get(..14)
                .is_some_and(|p| p.eq_ignore_ascii_case("authorization:"))
        {
            out.push_str("Authorization: [REDACTED]");
            let line_end = rest.find('\n').unwrap_or(rest.len());
            i += line_end;
            prev = Some(']');
            continue;
        }

        if boundary
            && rest
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("bearer"))
        {
            if let Some((ws_len, tok_len)) = consume_bearer_token_bytes(&rest[6..]) {
                out.push_str("Bearer [REDACTED]");
                i += 6 + ws_len + tok_len;
                prev = Some(']');
                continue;
            }
        }

        let mut matched_prefix: Option<&str> = None;
        if boundary {
            for prefix in ["sk-", "AIza", "xoxb-", "ghp_"] {
                if let Some(after) = rest.strip_prefix(prefix) {
                    let tok_len = consume_token_bytes(after);
                    if tok_len > 0 {
                        out.push_str("[REDACTED]");
                        i += prefix.len() + tok_len;
                        prev = Some(']');
                        matched_prefix = Some(prefix);
                    }
                    break;
                }
            }
        }
        if matched_prefix.is_some() {
            continue;
        }

        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
            prev = Some(ch);
        } else {
            break;
        }
    }

    if out.len() > MAX_PANIC_BREADCRUMB_BYTES {
        let mut idx = MAX_PANIC_BREADCRUMB_BYTES;
        while idx > 0 && !out.is_char_boundary(idx) {
            idx -= 1;
        }
        out.truncate(idx);
    }
    out
}

/// Deletes the oldest regular crash artifacts (`naru-crash-*.dmp` / `naru-panic-*.txt`)
/// in `dir` beyond `keep`. Refuses symlinks and Windows reparse points.
pub fn prune_old_crash_artifacts(dir: &Path, keep: usize) -> Result<usize, String> {
    validate_existing_real_dir(dir, "crashdumps")?;
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read crash dir ({}): {e}", dir.display()))?;

    let mut artifacts: Vec<(u128, String, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to enumerate crash dir entry: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_crash_artifact_name(&name) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed to stat crash artifact ({}): {e}", path.display()))?;
        if is_reparse_or_symlink(&meta) {
            return Err(format!(
                "refusing symlink or reparse point crash artifact: {}",
                path.display()
            ));
        }
        if !meta.is_file() {
            continue;
        }
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        artifacts.push((modified_ns, name, path));
    }

    if artifacts.len() <= keep {
        return Ok(0);
    }

    artifacts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = artifacts.len() - keep;
    let mut removed = 0usize;
    for (_, _, path) in artifacts.into_iter().take(to_remove) {
        if has_reparse_point(&path) {
            return Err(format!(
                "refusing symlink or reparse point crash artifact: {}",
                path.display()
            ));
        }
        fs::remove_file(&path)
            .map_err(|e| format!("failed to prune crash artifact ({}): {e}", path.display()))?;
        removed += 1;
    }
    Ok(removed)
}

/// Writes a scrubbed panic breadcrumb file (`naru-panic-<pid>-<unix_ms>.txt`, max 4,096 bytes)
/// inside `dir` and prunes artifacts beyond [`MAX_CRASH_ARTIFACTS`].
pub fn write_panic_breadcrumb(
    dir: &Path,
    message: &str,
    location: Option<&str>,
) -> Result<PathBuf, String> {
    validate_existing_real_dir(dir, "crashdumps")?;
    let pid = std::process::id();
    let loc = location.unwrap_or("unknown");

    let mut opened: Option<(PathBuf, fs::File, String)> = None;
    for _ in 0..64u32 {
        let ts = next_monotonic_ms();
        let file_name = format!("naru-panic-{pid}-{ts}.txt");
        let candidate = dir.join(file_name);
        match open_new_regular_file(&candidate) {
            Ok(file) => {
                let raw = format!("pid={pid}\nunix_ms={ts}\nlocation={loc}\nmessage={message}\n");
                let scrubbed = scrub_panic_text(&raw);
                opened = Some((candidate, file, scrubbed));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "failed to create panic breadcrumb ({}): {err}",
                    candidate.display()
                ));
            }
        }
    }

    let Some((path, mut file, scrubbed)) = opened else {
        return Err("exhausted unique filenames for panic breadcrumb".to_string());
    };
    file.write_all(scrubbed.as_bytes())
        .map_err(|e| format!("failed to write panic breadcrumb ({}): {e}", path.display()))?;
    drop(file);
    let _ = prune_old_crash_artifacts(dir, MAX_CRASH_ARTIFACTS);
    Ok(path)
}

fn extract_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn install_panic_hook_once() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(dir) = CRASH_DIR.get() {
                let message = extract_panic_payload(info.payload());
                let loc = info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
                let _ = write_panic_breadcrumb(dir, &message, loc.as_deref());
            }
            prev_hook(info);
        }));
    });
}

#[cfg(windows)]
fn install_exception_filter_once() {
    EXCEPTION_FILTER_ONCE.call_once(|| {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetUnhandledExceptionFilter(
                lp_top_level_exception_filter: Option<
                    unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
                >,
            ) -> *mut std::ffi::c_void;
        }
        // SAFETY: Installs a static process-wide Win32 unhandled exception filter.
        unsafe {
            SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
        }
    });
}

#[cfg(not(windows))]
fn install_exception_filter_once() {
    EXCEPTION_FILTER_ONCE.call_once(|| {});
}

#[cfg(windows)]
unsafe extern "system" fn unhandled_exception_filter(
    exception_pointers: *mut std::ffi::c_void,
) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    if DUMP_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    if let Some(dir) = CRASH_DIR.get() {
        let _ = write_minidump(dir, exception_pointers);
    }

    DUMP_IN_PROGRESS.store(false, Ordering::Release);
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(windows)]
fn write_minidump(dir: &Path, exception_pointers: *mut std::ffi::c_void) -> Result<PathBuf, String> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const MINI_DUMP_NORMAL: u32 = 0;

    // Win32 <minidumpapiset.h> uses `#include <pshpack4.h>`, so this struct is 4-byte packed.
    #[repr(C, packed(4))]
    struct MiniDumpExceptionInformation {
        thread_id: u32,
        exception_pointers: *mut c_void,
        client_pointers: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn LoadLibraryExW(lp_lib: *const u16, h_file: *mut c_void, dw_flags: u32) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    type FnMiniDumpWriteDump = unsafe extern "system" fn(
        h_process: *mut c_void,
        process_id: u32,
        h_file: *mut c_void,
        dump_type: u32,
        exception_param: *const MiniDumpExceptionInformation,
        user_stream_param: *const c_void,
        callback_param: *const c_void,
    ) -> i32;

    validate_existing_real_dir(dir, "crashdumps")?;

    let pid = std::process::id();
    let ts = next_monotonic_ms();
    let dump_path = dir.join(format!("naru-crash-{pid}-{ts}.dmp"));
    let file = open_new_regular_file(&dump_path)
        .map_err(|e| format!("failed to create minidump ({}): {e}", dump_path.display()))?;

    let dbghelp_w: Vec<u16> = "dbghelp.dll"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Loads system dbghelp.dll strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
    let module = unsafe {
        LoadLibraryExW(
            dbghelp_w.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        drop(file);
        let _ = fs::remove_file(&dump_path);
        return Err("failed to load System32 dbghelp.dll".to_string());
    }

    // SAFETY: Queries `MiniDumpWriteDump` from the loaded `dbghelp.dll` handle.
    let proc_addr = unsafe { GetProcAddress(module, c"MiniDumpWriteDump".as_ptr().cast()) };
    if proc_addr.is_null() {
        // SAFETY: `module` is a non-null HMODULE returned by `LoadLibraryExW`.
        unsafe {
            FreeLibrary(module);
        }
        drop(file);
        let _ = fs::remove_file(&dump_path);
        return Err("MiniDumpWriteDump symbol missing in dbghelp.dll".to_string());
    }

    // SAFETY: `proc_addr` matches the Win32 `MiniDumpWriteDump` ABI.
    let mini_dump_write_dump: FnMiniDumpWriteDump =
        unsafe { std::mem::transmute::<*const c_void, FnMiniDumpWriteDump>(proc_addr) };

    // SAFETY: Standard Win32 calls operating on the current process/thread and open file handle.
    let exc_info = MiniDumpExceptionInformation {
        thread_id: unsafe { GetCurrentThreadId() },
        exception_pointers,
        client_pointers: 0,
    };
    let exc_ptr = if exception_pointers.is_null() {
        std::ptr::null()
    } else {
        &exc_info as *const MiniDumpExceptionInformation
    };

    // SAFETY: Writes a `MiniDumpNormal` (0 = stack/threads/modules only) dump to `file`.
    let wrote = unsafe {
        mini_dump_write_dump(
            GetCurrentProcess(),
            GetCurrentProcessId(),
            file.as_raw_handle(),
            MINI_DUMP_NORMAL,
            exc_ptr,
            std::ptr::null(),
            std::ptr::null(),
        )
    };

    // SAFETY: Balances `LoadLibraryExW`.
    unsafe {
        FreeLibrary(module);
    }
    drop(file);

    if wrote == 0 {
        let _ = fs::remove_file(&dump_path);
        return Err("MiniDumpWriteDump returned FALSE".to_string());
    }

    let _ = prune_old_crash_artifacts(dir, MAX_CRASH_ARTIFACTS);
    Ok(dump_path)
}

/// Installs the local crash minidump collector and panic breadcrumb hook
/// for `<profile_dir>/naru/crashdumps`. Fails silently via `config::host_log`.
pub(crate) fn install(profile_dir: &Path) {
    let crash_dir = match prepare_crash_dir(profile_dir) {
        Ok(dir) => dir,
        Err(err) => {
            config::host_log(&format!("crash_dump: disabled ({err})"));
            return;
        }
    };

    if let Err(err) = prune_old_crash_artifacts(&crash_dir, MAX_CRASH_ARTIFACTS) {
        config::host_log(&format!("crash_dump: initial prune skipped ({err})"));
    }

    let _ = CRASH_DIR.set(crash_dir);
    install_panic_hook_once();
    install_exception_filter_once();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "naru-crash-dump-test-{tag}-{}-{}",
            std::process::id(),
            unix_ms_now()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn scrub_panic_text_masks_tokens_strips_controls_and_caps_4096() {
        let input = concat!(
            "panic in task-123: openai=sk-proj-secret_12345 ",
            "google=AIzaSyDummyKeyValue_99 ",
            "slack=xoxb-111-222-secret ",
            "github=ghp_abc123XYZ ",
            "auth1=\"Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\" ",
            "ctrl=\x00\x07\r\n\tok\n",
            "Authorization: Basic dXNlcjpzZWNyZXQ=\n",
            "tail-safe"
        );
        let scrubbed = scrub_panic_text(input);
        assert!(!scrubbed.contains("secret_12345"));
        assert!(!scrubbed.contains("AIzaSyDummyKeyValue"));
        assert!(!scrubbed.contains("xoxb-111"));
        assert!(!scrubbed.contains("ghp_abc123XYZ"));
        assert!(!scrubbed.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!scrubbed.contains("dXNlcjpzZWNyZXQ"));
        assert!(scrubbed.contains("task-123"));
        assert!(scrubbed.contains("ctrl=\n\tok\n"));
        assert!(!scrubbed.contains('\x00'));
        assert!(!scrubbed.contains('\r'));
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("Authorization: [REDACTED]"));
        assert!(scrubbed.contains("tail-safe"));

        // Verify UTF-8 boundary-safe truncation at 4,096 bytes.
        let long_korean = "가".repeat(2000); // 6,000 bytes
        let capped = scrub_panic_text(&long_korean);
        assert!(capped.len() <= MAX_PANIC_BREADCRUMB_BYTES);
        assert_eq!(capped.len() % 3, 0);
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }

    #[test]
    fn prune_old_crash_artifacts_keeps_newest_and_ignores_unrelated() {
        let dir = temp_test_dir("prune");
        for i in 1..=7 {
            let name = if i % 2 == 0 {
                format!("naru-crash-100-000{i}.dmp")
            } else {
                format!("naru-panic-100-000{i}.txt")
            };
            fs::write(dir.join(name), b"payload").expect("write artifact");
        }
        fs::write(dir.join("keep-me.log"), b"unrelated").expect("write unrelated");

        let removed = prune_old_crash_artifacts(&dir, MAX_CRASH_ARTIFACTS).expect("prune");
        assert_eq!(removed, 2);
        assert!(!dir.join("naru-panic-100-0001.txt").exists());
        assert!(!dir.join("naru-crash-100-0002.dmp").exists());
        assert!(dir.join("naru-panic-100-0003.txt").exists());
        assert!(dir.join("naru-panic-100-0007.txt").exists());
        assert!(dir.join("keep-me.log").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_panic_breadcrumb_writes_scrubbed_file_and_prunes_beyond_limit() {
        let profile = temp_test_dir("breadcrumb");
        let crash_dir = prepare_crash_dir(&profile).expect("prepare crash dir");

        let mut paths = Vec::new();
        for idx in 0..7 {
            let msg = format!("crash #{idx} sk-live-secret{idx}");
            let p = write_panic_breadcrumb(&crash_dir, &msg, Some("cef-host/src/frame.rs:10:5"))
                .expect("write breadcrumb");
            paths.push(p);
        }

        let last = paths.last().expect("last path");
        let text = fs::read_to_string(last).expect("read last breadcrumb");
        assert!(!text.contains("sk-live-secret"));
        assert!(text.contains("[REDACTED]"));
        assert!(text.contains("location=cef-host/src/frame.rs:10:5"));

        let remaining = fs::read_dir(&crash_dir)
            .expect("read crash_dir")
            .filter_map(|e| e.ok())
            .filter(|e| is_crash_artifact_name(&e.file_name().to_string_lossy()))
            .count();
        assert_eq!(remaining, MAX_CRASH_ARTIFACTS);

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn rejects_symlink_or_reparse_point_directories_and_artifacts() {
        let root = temp_test_dir("reparse");
        let real_target = root.join("real-target");
        fs::create_dir_all(&real_target).expect("create real target");

        let link_profile = root.join("link-profile");

        #[cfg(windows)]
        let created_link = {
            // Try directory symlink first; if developer mode/privilege is absent,
            // fall back to a directory junction via `cmd /c mklink /J` (reparse point 0x0400).
            if std::os::windows::fs::symlink_dir(&real_target, &link_profile).is_ok() {
                true
            } else {
                let status = std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &link_profile.to_string_lossy(),
                        &real_target.to_string_lossy(),
                    ])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                status
            }
        };
        #[cfg(not(windows))]
        let created_link = std::os::unix::fs::symlink(&real_target, &link_profile).is_ok();

        if created_link {
            let err = prepare_crash_dir(&link_profile).expect_err("must reject link profile");
            assert!(err.contains("symlink") || err.contains("reparse"));

            let normal_profile = root.join("normal-profile");
            let naru_dir = normal_profile.join("naru");
            fs::create_dir_all(&naru_dir).expect("create naru_dir");
            let link_crash = naru_dir.join("crashdumps");
            #[cfg(windows)]
            let sub_ok = if std::os::windows::fs::symlink_dir(&real_target, &link_crash).is_ok() {
                true
            } else {
                std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &link_crash.to_string_lossy(),
                        &real_target.to_string_lossy(),
                    ])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            };
            #[cfg(not(windows))]
            let sub_ok = std::os::unix::fs::symlink(&real_target, &link_crash).is_ok();

            if sub_ok {
                assert!(prepare_crash_dir(&normal_profile).is_err());
                assert!(prune_old_crash_artifacts(&link_crash, 5).is_err());
                assert!(write_panic_breadcrumb(&link_crash, "boom", None).is_err());
            }
        }

        let _ = fs::remove_dir_all(&root);
    }
}
