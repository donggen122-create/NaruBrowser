//! Writes a realistic synthetic Naru 0.8 profile for import tests
//! (docs/CEF_C3_MIGRATION.md). Nothing in it belongs to a real account.
//!
//! cargo run --offline --no-default-features --example make_v08_profile -- <empty folder>

use std::fs;
use std::path::{Path, PathBuf};

use naru_browser::ai_workspace::{self, MessageAuthor, StoredMessage, Workspace};
use naru_browser::browser_data::HistoryStore;
use naru_browser::browser_settings::{self, BrowserSettings};
use naru_browser::model::{Bookmark, BrowserState, GroupColor, Tab, TabGroup};
use naru_browser::storage;

fn main() {
    let Some(folder) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: make_v08_profile <empty folder>");
        std::process::exit(2);
    };
    if let Err(error) = run(&folder) {
        eprintln!("make_v08_profile: {error}");
        std::process::exit(1);
    }
}

fn run(folder: &Path) -> Result<(), String> {
    let text = |error: std::io::Error| error.to_string();
    fs::create_dir_all(folder).map_err(text)?;
    if fs::read_dir(folder).map_err(text)?.next().is_some() {
        return Err(format!("{} is not empty", folder.display()));
    }
    let folder = &std::path::absolute(folder).map_err(text)?;

    // Tabs: one pinned, two groups (one collapsed), one blank tab that an
    // import skips. The active tab is the last one.
    let tab = |id: u64, title: &str, url: &str, pinned: bool, group_id: Option<u64>| Tab {
        id,
        title: title.into(),
        url: url.into(),
        pinned,
        group_id,
    };
    let session = BrowserState {
        tabs: vec![
            tab(1, "Example Domain", "http://127.0.0.1:9/example.com/", true, None),
            tab(2, "Rust", "http://127.0.0.1:9/www.rust-lang.org/", false, Some(1)),
            tab(
                3,
                "The Rust Book",
                "http://127.0.0.1:9/doc.rust-lang.org/book/",
                false,
                Some(1),
            ),
            tab(
                4,
                "Cargo",
                "http://127.0.0.1:9/doc.rust-lang.org/cargo/",
                false,
                Some(1),
            ),
            tab(
                5,
                "웹 브라우저 - 위키백과",
                "http://127.0.0.1:9/ko.wikipedia.org/wiki/%EC%9B%B9_%EB%B8%8C%EB%9D%BC%EC%9A%B0%EC%A0%80",
                false,
                Some(2),
            ),
            tab(
                6,
                "Chromium Embedded Framework",
                "http://127.0.0.1:9/en.wikipedia.org/wiki/Chromium_Embedded_Framework",
                false,
                Some(2),
            ),
            tab(7, "새 탭", "about:blank", false, None),
            tab(
                8,
                "Example Org",
                "http://127.0.0.1:9/example.org/?from=naru-0.8",
                false,
                None,
            ),
        ],
        active_id: 8,
        bookmarks: [
            ("Example Domain", "http://127.0.0.1:9/example.com/"),
            ("Example Net", "http://127.0.0.1:9/example.net/"),
            ("Rust", "http://127.0.0.1:9/www.rust-lang.org/"),
            ("crates.io", "http://127.0.0.1:9/crates.io/"),
            ("docs.rs", "http://127.0.0.1:9/docs.rs/"),
            ("MDN", "http://127.0.0.1:9/developer.mozilla.org/ko/"),
            ("위키백과", "http://127.0.0.1:9/ko.wikipedia.org/"),
            ("내 컴퓨터의 메모", "file:///C:/Users/Public/notes.html"),
            ("IANA", "http://127.0.0.1:9/www.iana.org/domains/reserved"),
            ("HTTP 로컬 서버", "http://localhost:8080/"),
            ("W3C", "http://127.0.0.1:9/www.w3.org/"),
            ("WHATWG", "http://127.0.0.1:9/html.spec.whatwg.org/"),
        ]
        .iter()
        .map(|(title, url)| Bookmark {
            title: title.to_string(),
            url: url.to_string(),
        })
        .collect(),
        next_id: 9,
        groups: vec![
            TabGroup {
                id: 1,
                title: "러스트".into(),
                color: GroupColor::Blue,
                collapsed: false,
            },
            TabGroup {
                id: 2,
                title: "읽을거리".into(),
                color: GroupColor::Green,
                collapsed: true,
            },
        ],
        closed: Vec::new(),
        next_group_id: 3,
    };
    storage::save(&folder.join("session.json"), &session)?;

    // 40 visits, one minute apart, ending 2026-11-01 00:00 UTC.
    let mut history = HistoryStore::open(folder)?;
    let newest: u64 = 1_793_491_200_000;
    for index in 0..40u64 {
        let url = match index % 4 {
            0 => format!("http://127.0.0.1:9/example.com/articles/{index}"),
            1 => format!("http://127.0.0.1:9/example.org/notes/{index}?q=naru"),
            2 => format!("http://127.0.0.1:9/doc.rust-lang.org/std/index.html?page={index}"),
            _ => format!("http://127.0.0.1:9/example.net/list/{index}#top"),
        };
        let visited = newest - (39 - index) * 60_000;
        history.record_visit(&url, &format!("방문한 문서 {index}"), visited)?;
    }
    // A repeated visit: one entry with visit_count 2.
    history.record_visit(
        "http://127.0.0.1:9/example.com/articles/0",
        "방문한 문서 0",
        newest,
    )?;

    // Two conversations, one of them in a project.
    let mut workspace = Workspace::default();
    let project = workspace.create_project("나루 브라우저", "답은 한국어로 짧게 한다.")?;
    let author = |provider: &str, model: &str| {
        Some(MessageAuthor {
            provider: provider.into(),
            model: model.into(),
        })
    };
    let first = workspace.create_conversation(Some(&project), "openai-codex", "gpt-5.5")?;
    workspace.rename_conversation(&first, "CEF 전환 계획")?;
    for (role, text) in [
        ("user", "WebView2에서 CEF로 옮길 때 무엇부터 해야 해?"),
        (
            "assistant",
            "프로필 자료 이전 계획부터 세우는 것이 좋습니다. (합성 자료)",
        ),
        ("user", "탭 그룹은 어떻게 옮겨?"),
        (
            "assistant",
            "확장의 chrome.tabGroups로 다시 만듭니다. (합성 자료)",
        ),
    ] {
        let from = (role == "assistant")
            .then(|| author("openai-codex", "gpt-5.5"))
            .flatten();
        workspace.push_message(
            &first,
            StoredMessage::new(role, text.into(), "complete", from),
        )?;
    }
    let second = workspace.create_conversation(None, "claude-code", "sonnet")?;
    workspace.rename_conversation(&second, "북마크 정리")?;
    for (role, text) in [
        ("user", "북마크를 주제별로 나눠 줘."),
        (
            "assistant",
            "개발 문서와 참고 사이트로 나눌 수 있습니다. (합성 자료)",
        ),
    ] {
        let from = (role == "assistant")
            .then(|| author("claude-code", "sonnet"))
            .flatten();
        workspace.push_message(
            &second,
            StoredMessage::new(role, text.into(), "complete", from),
        )?;
    }
    ai_workspace::save(folder, &workspace)?;

    // Random bytes with the file names of the sealed records: not an account,
    // and not decryptable by anything.
    let noise = |blocks: usize| -> Vec<u8> {
        (0..blocks)
            .flat_map(|_| *uuid::Uuid::new_v4().as_bytes())
            .collect()
    };
    let ai = folder.join("ai");
    let write = |relative: &str, bytes: &[u8]| -> Result<(), String> {
        let path = ai.join(relative);
        fs::create_dir_all(path.parent().unwrap_or(&ai)).map_err(text)?;
        fs::write(&path, bytes).map_err(text)
    };
    write("openai/account.dpapi", &noise(24))?;
    write("claude/credentials.dpapi", &noise(20))?;
    // The plain file an import must leave behind.
    write(
        "claude/.credentials.json",
        br#"{"synthetic":true,"note":"not a credential; must not be imported"}"#,
    )?;
    write(
        "runs/3c1e8f0a-5b7d-4c21-9a6e-0d2f4b8c7e15.jsonl",
        b"{\"synthetic\":true,\"note\":\"placeholder agent run journal\"}\n",
    )?;

    browser_settings::save(
        folder,
        &BrowserSettings {
            search_engine: "naver".into(),
            ..BrowserSettings::default()
        },
    )?;
    fs::write(
        folder.join("download-history.json"),
        br#"{"version":1,"records":[]}"#,
    )
    .map_err(text)?;

    // One unpacked extension in the 0.8 registry (id -> source folder).
    let extension = folder.join("unpacked").join("demo-extension");
    fs::create_dir_all(&extension).map_err(text)?;
    fs::write(
        extension.join("manifest.json"),
        r#"{"manifest_version":3,"name":"나루 데모 확장","version":"1.0.0"}"#,
    )
    .map_err(text)?;
    let registry = serde_json::json!({
        "sources": {"abcdefghijklmnopabcdefghijklmnop": extension.to_string_lossy()}
    });
    let registry = serde_json::to_vec_pretty(&registry).map_err(|error| error.to_string())?;
    fs::write(folder.join("extensions.json"), registry).map_err(text)?;

    println!(
        "synthetic 0.8 profile: {}\n  tabs 8 (1 pinned, 2 groups, 1 about:blank), bookmarks 12 (1 file:), visits {}, conversations 2, projects 1, extensions 1, search engine naver",
        folder.display(),
        history.len()
    );
    Ok(())
}
