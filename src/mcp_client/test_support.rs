//! What the tests of the MCP client share: the fake stdio server, the fake
//! remote server with its authorization server, and a look at whether a
//! process is still running.
//!
//! The fake stdio server is `examples/fake_mcp_server.rs`. `cargo test
//! --lib` does not build examples, so the first test that needs it builds
//! it with the cargo that runs the tests (`cargo build --offline --locked
//! --example fake_mcp_server`, once per test run, a no-op when it is
//! fresh). It lands in the `examples` folder next to the `deps` folder of
//! the test binary: the nested build inherits `CARGO_TARGET_DIR` and uses
//! the same profile folder.
//!
//! The fake remote server is the same source the example uses, compiled
//! into the tests: it runs inside the test process, on 127.0.0.1.

#[path = "../../examples/support/fake_remote.rs"]
pub(crate) mod fake_remote;

use crate::cargo_test_support::{build_fixture, profile_dir};
use std::{
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    },
};

/// What the fake stdio server is asked to do; see the example's source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FakeMode {
    Ok,
    OkWithChild,
    OldVersion,
    BadVersion,
    Chatty,
    Noisy,
    Exit3,
    ListFails,
    HangWithChild,
    /// Tools that answer with everything a result can hold.
    ToolsRich,
}

impl FakeMode {
    pub(crate) fn arg(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::OkWithChild => "ok-with-child",
            Self::OldVersion => "old-version",
            Self::BadVersion => "bad-version",
            Self::Chatty => "chatty",
            Self::Noisy => "noisy",
            Self::Exit3 => "exit3",
            Self::ListFails => "list-fails",
            Self::HangWithChild => "hang-with-child",
            Self::ToolsRich => "tools-rich",
        }
    }
}

/// The path of the fake stdio server, built on first use.
pub(crate) fn fake_server() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let test_binary = std::env::current_exe().expect("the test binary has a path");
        let profile_dir = profile_dir(&test_binary);
        let path = profile_dir.join("examples").join("fake_mcp_server.exe");
        build_fixture(profile_dir, "--example", "fake_mcp_server", &path)
            .unwrap_or_else(|error| panic!("{error}"));
        path
    })
    .clone()
}

/// Whether a process with this id exists and has not ended.
pub(crate) fn process_alive(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        ) else {
            return false;
        };
        let ended = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(handle);
        !ended
    }
}

/// The process ids a fake server reported as `pid=<id>`.
pub(crate) fn pids(text: &str) -> Vec<u32> {
    text.split_whitespace()
        .filter_map(|word| word.strip_prefix("pid="))
        .map(|pid| pid.parse().unwrap())
        .collect()
}

/// `text` names `expected` processes and none of them runs any more.
pub(crate) fn assert_gone(text: &str, expected: usize) {
    let pids = pids(text);
    assert_eq!(pids.len(), expected, "{text}");
    // A process that was just killed may take a moment to be gone.
    let limit = Instant::now() + Duration::from_secs(3);
    for pid in pids {
        while process_alive(pid) {
            assert!(Instant::now() < limit, "process {pid} is still running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A port of 127.0.0.1 that was free a moment ago.
pub(crate) fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port()
}

/// A folder below the temporary folder that goes with the test.
pub(crate) struct TestDir(pub PathBuf);

impl TestDir {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("naru-mcp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
