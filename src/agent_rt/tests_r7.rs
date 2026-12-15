//! Tests of the skills in a run (docs/CEF_R7_SKILLS.md, 3): the list in the
//! prompt, the record of a skill that was read, and the notices that point
//! the model at skills.

use super::super::provider::ProviderRequest;
use super::*;
use crate::skill_store::testing::put;

fn skill_md(name: &str, description: &str, extra: &str) -> String {
    format!(
        "---\nname: \"{name}\"\ndescription: \"{description}\"\n{extra}---\n\n# {name}\n\nSteps.\n"
    )
}

const KEYWORD: &str = "autoInject:\n  keywords: [\"지표\"]\n";

/// Writes `skills\user\<folder>\SKILL.md` below the account root of `root`
/// and gives its path.
fn user_skill(root: &TestDir, folder: &str, text: &str) -> PathBuf {
    let path = Harness::account_root(root)
        .join("skills")
        .join("user")
        .join(folder)
        .join("SKILL.md");
    put(&path, text);
    path
}

fn prompt_of(request: &ProviderRequest) -> String {
    format!("{}{}", request.system_shared, request.system_session)
}

fn site_skill_rows(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|row| row["role"] == "system-message" && row["kind"] == "site_skill")
        .collect()
}

fn stored_tool_state(dir: &std::path::Path) -> Value {
    let record: Value =
        serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap();
    record["tool_state"].clone()
}

/// A tool that says the agent went to a page, as `repl` does, under its
/// name: an address in the details of any other tool is not looked at.
struct NavTool;

impl Tool for NavTool {
    fn name(&self) -> &str {
        "repl"
    }

    fn description(&self) -> &str {
        "A tool of the tests."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn execute(&self, _: &Value, _: &ToolContext<'_>) -> Result<ToolOutput, String> {
        Ok(ToolOutput::text("went")
            .with_details(json!({"currentUrl": "https://Shop.Example.com/cart"})))
    }
}

#[test]
fn skill_page_readers_require_read_declaration_and_matching_site() {
    use crate::skill_store::{path_key, scan, Root, Source};
    let root = TestDir::new();
    let path = user_skill(
        &root,
        "report",
        &skill_md(
            "report",
            "Reads a report",
            "siteSpecific: true\npageScripts: [table-data]\nautoInject:\n  url: [shop.example.com/cart]\n",
        ),
    );
    let roots = [Root {
        path: Harness::account_root(&root).join("skills/user"),
        source: Source::User,
    }];
    let mut catalog = scan(&roots, &Default::default());
    let read = [path_key(&path)];
    let url = "https://shop.example.com/cart";
    let allowed = |catalog: &[_], read: &[String], script, url| {
        super::super::skills::allows_page_script(catalog, read, "report", script, url)
    };
    assert!(allowed(&catalog, &read, "table-data", url));
    assert!(!allowed(&catalog, &[], "table-data", url));
    assert!(!allowed(&catalog, &read, "document-outline", url));
    assert!(!allowed(
        &catalog,
        &read,
        "table-data",
        "https://elsewhere.example/"
    ));
    catalog[0].enabled = false;
    assert!(!allowed(&catalog, &read, "table-data", url));
}

#[test]
fn the_prompt_lists_the_skills_that_are_offered_and_nothing_else() {
    // No skill: no block.
    let harness = Harness::new(vec![Step::text("a")]);
    harness.session("s1");
    harness.run("s1", "hi");
    assert!(!prompt_of(&harness.provider.requests()[0]).contains("skills_instructions"));

    let root = TestDir::new();
    let weekly = user_skill(
        &root,
        "weekly",
        &skill_md("weekly-report", "Use for the weekly  report <b>", ""),
    );
    user_skill(
        &root,
        "off",
        &skill_md("switched-off", "x", "disabled: true\n"),
    );
    user_skill(
        &root,
        "site",
        &skill_md("site-guide", "x", "siteSpecific: true\n"),
    );
    user_skill(
        &root,
        "inner",
        &skill_md("inner-one", "x", "metadata:\n  internal: true\n"),
    );
    let harness = Harness::at(root, vec![Step::text("c")], |_| {});
    harness.session("s2");
    harness.run("s2", "hi");
    let prompt = prompt_of(&harness.provider.requests()[0]);
    let block = prompt
        .split("<skills_instructions>")
        .nth(1)
        .and_then(|rest| rest.split("</skills_instructions>").next())
        .expect("the block");
    assert!(block.contains("Open a `SKILL.md` with `read_file` only when you decide"));
    assert!(block.contains("`references/`"));
    assert!(!block.contains("scripts/"));
    let lines: Vec<&str> = block
        .lines()
        .skip_while(|line| *line != "Available skills:")
        .skip(1)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        lines,
        [format!(
            "weekly-report: Use for the weekly report &lt;b> (path: {})",
            weekly.display()
        )]
    );
    // The block is before the part of the session.
    assert!(
        prompt.find("</skills_instructions>").unwrap()
            < prompt.find("# Working directory").unwrap()
    );
    // The body of a skill is not in the prompt.
    assert!(!prompt.contains("Steps."));
}

#[test]
fn a_skill_file_that_is_read_is_recorded_and_the_result_names_the_skill() {
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        let root = TestDir::new();
        let path = user_skill(&root, "weekly", &skill_md("weekly-report", "d", ""));
        let other = user_skill(&root, "weekly/references/a", "plain text\n");
        let steps = vec![
            Step::tool_call("c1", "read_file", json!({"path": path.to_string_lossy()})),
            Step::tool_call("c2", "read_file", json!({"path": other.to_string_lossy()})),
            Step::text("done"),
        ];
        let harness = Harness::at(root, steps, |_| {});
        let dir = harness.session_with("s1", mode, None);
        harness.run("s1", "do it");
        // No question: the folder is readable in every mode.
        let rows = harness.rows("s1");
        let done = results(&rows);
        assert_eq!(done.len(), 2, "{mode:?}");
        assert!(
            !done[0].1 && done[0].2.contains("# weekly-report"),
            "{mode:?} {done:?}"
        );
        assert!(!done[1].1, "{mode:?} {done:?}");
        let results: Vec<&Value> = rows
            .iter()
            .filter(|row| row["role"] == "toolResult")
            .collect();
        assert_eq!(results[0]["details"]["skill"], "weekly-report");
        assert!(results[1]["details"].get("skill").is_none());
        // `session.json` has it, as the store writes a path.
        assert_eq!(
            stored_tool_state(&dir)["read_skills"],
            json!([crate::skill_store::path_key(&path)]),
            "{mode:?}"
        );
    }
}

#[test]
fn a_message_that_names_a_skill_gets_a_notice_once() {
    let root = TestDir::new();
    let path = user_skill(&root, "weekly", &skill_md("weekly-report", "d", KEYWORD));
    let harness = Harness::at(root, vec![Step::text("one"), Step::text("two")], |_| {});
    let dir = harness.session("s1");
    harness.run("s1", "지표를 정리해 줘");
    let rows = harness.rows("s1");
    let notices = site_skill_rows(&rows);
    assert_eq!(notices.len(), 1);
    // Right after the user row.
    let at = rows
        .iter()
        .position(|row| row["role"] == "system-message")
        .unwrap();
    assert_eq!(rows[at - 1]["role"], "user");
    let content = notices[0]["content"].as_str().unwrap();
    assert!(content.starts_with("Skill documents that may apply to this task are listed below"));
    assert!(content.ends_with(&format!("\n\nweekly-report: {}", path.display())));
    // The model got it as a system message after the user message.
    let texts = user_texts(&harness.provider.requests()[0].messages);
    assert_eq!(texts.len(), 2);
    assert!(texts[1].starts_with("user:<system_message>\nSkill documents that may apply"));
    assert_eq!(
        stored_tool_state(&dir)["sent_skill_signatures"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // The same set is not announced again.
    harness.run("s1", "다시 지표");
    assert_eq!(site_skill_rows(&harness.rows("s1")).len(), 1);
}

#[test]
fn a_skill_that_was_read_is_not_announced() {
    let root = TestDir::new();
    let path = user_skill(&root, "weekly", &skill_md("weekly-report", "d", KEYWORD));
    let steps = vec![
        Step::tool_call("c1", "read_file", json!({"path": path.to_string_lossy()})),
        Step::text("x"),
        Step::text("y"),
    ];
    let harness = Harness::at(root, steps, |_| {});
    harness.session("s1");
    harness.run("s1", "hello");
    harness.run("s1", "지표 다시");
    assert!(site_skill_rows(&harness.rows("s1")).is_empty());
}

#[test]
fn a_steering_message_and_a_queued_one_are_looked_at_too() {
    let root = TestDir::new();
    user_skill(&root, "weekly", &skill_md("weekly-report", "d", KEYWORD));
    user_skill(
        &root,
        "billing",
        &skill_md("billing", "d", "autoInject:\n  keywords: [\"청구\"]\n"),
    );
    let gate = Gate::new();
    let steps = vec![
        Step::tool_call("c1", "get_time", json!({})).gated_at_end(&gate),
        Step::text("steered"),
        Step::text("queued"),
    ];
    let harness = Harness::at(root, steps, |_| {});
    harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Steer {
                message: "지표도 봐 줘".into(),
                expected_turn_id: None,
            },
        )
        .unwrap();
    harness
        .send(
            "s1",
            Command::Queue {
                message: "청구서 정리".into(),
            },
        )
        .unwrap();
    gate.release();
    harness.wait("s1");
    let rows = harness.rows("s1");
    let names: Vec<&str> = site_skill_rows(&rows)
        .iter()
        .map(|row| row["content"].as_str().unwrap().lines().last().unwrap())
        .map(|line| line.split(':').next().unwrap())
        .collect();
    assert_eq!(names, ["weekly-report", "billing"]);
    // Each notice follows the user row it belongs to.
    for (index, row) in rows.iter().enumerate() {
        if row["kind"] == "site_skill" {
            assert_eq!(rows[index - 1]["role"], "user", "{rows:?}");
        }
    }
}

#[test]
fn a_page_the_agent_goes_to_calls_up_its_skills_before_the_next_model_call() {
    let root = TestDir::new();
    let path = user_skill(
        &root,
        "cart",
        &skill_md(
            "cart-guide",
            "d",
            "autoInject:\n  url:\n    - shop.example.com/cart\n",
        ),
    );
    let steps = vec![
        Step::tool_call("c1", "repl", json!({})),
        Step::text("done"),
        Step::tool_call("c2", "repl", json!({})),
        Step::text("again"),
    ];
    let harness = Harness::at(root, steps, |options| {
        options.extra_tools.push(Arc::new(NavTool));
    });
    harness.session_with("s1", PermissionMode::FullAccess, None);
    harness.run("s1", "open the cart");
    let rows = harness.rows("s1");
    assert_eq!(site_skill_rows(&rows).len(), 1);
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 2);
    // The first call did not have it; the second one has it after the
    // result of the tool.
    assert!(!user_texts(&requests[0].messages)
        .iter()
        .any(|text| text.contains("cart-guide")));
    let second = user_texts(&requests[1].messages);
    let last = second.last().unwrap();
    assert!(last.starts_with("user:<system_message>\nSkill documents that may apply"));
    assert!(last.contains(&format!("cart-guide: {}", path.display())));
    assert!(second[second.len() - 2].starts_with("result:"));

    // Going there again says nothing new.
    harness.run("s1", "again");
    assert_eq!(site_skill_rows(&harness.rows("s1")).len(), 1);
}

#[test]
fn a_skill_of_the_project_is_found_only_in_that_project() {
    let root = TestDir::new();
    let path = Harness::account_root(&root)
        .join("projects")
        .join("p1")
        .join(".agents")
        .join("skills")
        .join("local")
        .join("SKILL.md");
    put(&path, &skill_md("local-one", "only here", ""));
    let harness = Harness::at(root, vec![Step::text("a"), Step::text("b")], |_| {});
    harness.session_with("in", PermissionMode::Guard, Some("p1"));
    harness.session("out");
    harness.run("in", "hi");
    harness.run("out", "hi");
    let requests = harness.provider.requests();
    assert!(prompt_of(&requests[0])
        .contains(&format!("local-one: only here (path: {})", path.display())));
    assert!(!prompt_of(&requests[1]).contains("local-one"));
}

#[test]
fn the_built_in_skill_creator_is_a_valid_skill_with_the_two_fields() {
    let text = include_str!("../../cef-host/skills/builtin/skill-creator/SKILL.md");
    let parsed = crate::skill_store::parse_skill_md(text).expect("valid frontmatter");
    assert_eq!(parsed.meta.name, "skill-creator");
    assert!(parsed.meta.description.starts_with("Use when"));
    assert!(parsed.body.contains("write_file"));
    assert!(parsed.body.contains("skills/user"));
}

#[test]
fn the_built_in_visualize_skill_describes_the_visual_block() {
    let text = include_str!("../../cef-host/skills/builtin/visualize/SKILL.md");
    let parsed = crate::skill_store::parse_skill_md(text).expect("valid frontmatter");
    assert_eq!(parsed.meta.name, "visualize");
    assert!(parsed.meta.description.starts_with("Use when"));
    assert!(parsed.body.contains("```visual"));
}

#[test]
fn the_built_in_site_guides_match_only_their_own_pages() {
    let github = include_str!("../../cef-host/skills/builtin/github-release-notes/SKILL.md");
    let calendar = include_str!("../../cef-host/skills/builtin/google-calendar-draft/SKILL.md");
    let github = crate::skill_store::parse_skill_md(github).expect("valid frontmatter");
    let calendar = crate::skill_store::parse_skill_md(calendar).expect("valid frontmatter");
    assert_eq!(github.meta.name, "github-release-notes");
    assert_eq!(calendar.meta.name, "google-calendar-draft");
    // Site guides: not in the general list, not hidden, no keyword trigger.
    for parsed in [&github, &calendar] {
        assert!(parsed.meta.site_specific && !parsed.meta.internal && !parsed.meta.disabled);
        assert!(parsed.meta.keywords.is_empty() && parsed.meta.page_scripts.is_empty());
    }
    let fits = |meta: &crate::skill_store::Frontmatter, page: &str| {
        let url = url::Url::parse(page).unwrap();
        meta.urls
            .iter()
            .any(|pattern| crate::skill_store::url_score(pattern, &url).is_some())
    };
    for page in [
        "https://github.com/acme/tool/releases",
        "https://github.com/acme/tool/releases/",
        "https://github.com/acme/tool/releases/tag/v1.2.0",
        "https://github.com/acme/tool/releases?page=2",
    ] {
        assert!(fits(&github.meta, page), "{page}");
        assert!(!fits(&calendar.meta, page), "{page}");
    }
    for page in [
        "https://calendar.google.com/calendar",
        "https://calendar.google.com/calendar/u/0/r/week",
    ] {
        assert!(fits(&calendar.meta, page), "{page}");
        assert!(!fits(&github.meta, page), "{page}");
    }
    for page in [
        "https://github.com/acme/tool",
        "https://github.com/acme/tool/issues",
        "https://github.com/acme/tool/tree/main/releases",
        "https://github.com/acme/tool/blob/main/releases/tag/v1",
        "https://example.com/acme/tool/releases",
        "https://github.com.evil.test/acme/tool/releases",
        "https://notgithub.com/acme/tool/releases/tag/v1",
        "https://calendar.google.com.evil.test/calendar/u/0/r",
        "https://evilcalendar.google.com/calendar",
        "https://calendar.google.com/mail",
    ] {
        assert!(!fits(&github.meta, page), "{page}");
        assert!(!fits(&calendar.meta, page), "{page}");
    }
    // The calendar guide teaches the existing block, with a JSON example.
    assert!(calendar.body.contains("```calendar-event-draft"));
    let example = calendar
        .body
        .split("```calendar-event-draft\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```").next())
        .unwrap();
    let draft: Value = serde_json::from_str(example).unwrap();
    assert!(draft["start"].as_str().unwrap().ends_with("+09:00"));
    assert!(draft["attendees"].is_array());
}

#[test]
fn a_release_guide_is_announced_only_after_its_page_is_mentioned() {
    let root = TestDir::new();
    let name = "github-release-notes";
    let file = Harness::account_root(&root)
        .join("skills/builtin")
        .join(name)
        .join("SKILL.md");
    put(&file, include_str!("../../cef-host/skills/builtin/github-release-notes/SKILL.md"));
    let harness = Harness::at(root, vec![Step::text("a"), Step::text("b")], |_| {});
    harness.session("guide");
    harness.run("guide", "https://github.com/demo/docs/tree/main/releases");
    assert!(site_skill_rows(&harness.rows("guide")).is_empty());
    harness.run("guide", "https://github.com/demo/docs/releases/tag/v1");
    let rows = harness.rows("guide");
    let notes = site_skill_rows(&rows);
    assert_eq!(notes.len(), 1);
    assert!(notes[0]["content"].as_str().unwrap().contains("github-release-notes:"));
}

#[test]
fn search_tools_is_there_for_a_session_that_has_skills_and_finds_them() {
    // No skill and no server: no `search_tools`.
    let harness = Harness::new(vec![Step::text("a")]);
    harness.session("s0");
    harness.run("s0", "hi");
    assert!(!harness.provider.requests()[0]
        .tools
        .iter()
        .any(|tool| tool.name == "search_tools"));

    let root = TestDir::new();
    let weekly = user_skill(
        &root,
        "weekly",
        &skill_md(
            "weekly-report",
            "Use for the weekly  report <b>",
            "autoInject:\n  keywords: [\"지표\"]\n",
        ),
    );
    user_skill(
        &root,
        "off",
        &skill_md("report-off", "report", "disabled: true\n"),
    );
    user_skill(
        &root,
        "inner",
        &skill_md("report-inner", "report", "metadata:\n  internal: true\n"),
    );
    let site = user_skill(
        &root,
        "site",
        &skill_md("report-site", "report for a shop", "siteSpecific: true\n"),
    );
    let steps = vec![
        Step::tool_call("c1", "search_tools", json!({"query": "weekly"})),
        Step::tool_call("c2", "search_tools", json!({"query": "지표"})),
        Step::tool_call("c3", "search_tools", json!({"query": "report", "limit": 2})),
        Step::tool_call("c4", "search_tools", json!({"query": "zzzqqq"})),
        Step::text("done"),
    ];
    let harness = Harness::at(root, steps, |_| {});
    let dir = harness.session("s1");
    harness.run("s1", "hi");
    let request = &harness.provider.requests()[0];
    assert!(request.tools.iter().any(|tool| tool.name == "search_tools"));
    let rows = harness.rows("s1");
    let done = results(&rows);
    let sentence = "Read a skill's SKILL.md with `read_file` before you use it, and follow it.";
    let line = format!(
        "skill weekly-report: Use for the weekly report &lt;b> (path: {})",
        weekly.display()
    );
    assert!(!done[0].1, "{done:?}");
    assert!(
        done[0].2.contains(&format!("{line}\n{sentence}")),
        "{}",
        done[0].2
    );
    // By a keyword.
    assert!(done[1].2.contains(&line), "{}", done[1].2);
    // A skill for one site is found; a switched-off one and an internal one
    // are not.
    assert!(done[2].2.contains(&format!(
        "skill report-site: report for a shop (path: {})",
        site.display()
    )));
    assert!(!done[2].2.contains("report-off") && !done[2].2.contains("report-inner"));
    assert_eq!(done[3].2, "일치하는 도구가 없습니다.");
    // Searching reads nothing, announces nothing and loads nothing.
    let state = stored_tool_state(&dir);
    assert_eq!(state["read_skills"], json!([]));
    assert!(site_skill_rows(&rows).is_empty());
    let results: Vec<&Value> = rows
        .iter()
        .filter(|row| row["role"] == "toolResult")
        .collect();
    assert_eq!(results[0]["details"]["skills"], json!(["weekly-report"]));
    assert_eq!(results[0]["details"]["loaded"], json!([]));
}

#[test]
fn builtin_six_site_skills_parse_and_autoinject_match() {
    struct Case {
        name: &'static str,
        raw: &'static str,
        positives: &'static [&'static str],
        negatives: &'static [&'static str],
    }

    let cases = [
        Case {
            name: "gmail-draft",
            raw: include_str!("../../cef-host/skills/builtin/gmail-draft/SKILL.md"),
            positives: &[
                "https://mail.google.com/mail",
                "https://mail.google.com/mail/u/0/#inbox",
                "https://mail.google.com/mail/u/1/#sent/FMfcgz",
            ],
            negatives: &[
                "https://mail.google.com.evil.test/mail/u/0/",
                "https://docs.google.com/document/d/123",
                "https://calendar.google.com/calendar/u/0/r",
            ],
        },
        Case {
            name: "google-docs-review",
            raw: include_str!("../../cef-host/skills/builtin/google-docs-review/SKILL.md"),
            positives: &[
                "https://docs.google.com/document/d/1AbCdEf/edit",
                "https://docs.google.com/document/d/xyz/view",
            ],
            negatives: &[
                "https://docs.google.com/spreadsheets/d/1AbCdEf/edit",
                "https://docs.google.com.evil.test/document/d/1AbCdEf/edit",
            ],
        },
        Case {
            name: "google-sheets-analysis",
            raw: include_str!("../../cef-host/skills/builtin/google-sheets-analysis/SKILL.md"),
            positives: &[
                "https://docs.google.com/spreadsheets/d/1SheetId/edit#gid=0",
                "https://docs.google.com/spreadsheets/d/abc/view",
            ],
            negatives: &[
                "https://docs.google.com/document/d/1SheetId/edit",
                "https://docs.google.com.evil.test/spreadsheets/d/1SheetId/edit",
            ],
        },
        Case {
            name: "notion-workspace",
            raw: include_str!("../../cef-host/skills/builtin/notion-workspace/SKILL.md"),
            positives: &[
                "https://www.notion.so/team/Roadmap-1234",
                "https://notion.so/my-workspace/Page-5678",
                "https://acme.notion.site/Public-Spec-9999",
            ],
            negatives: &[
                "https://evilnotion.so/team/Roadmap",
                "https://www.notion.so.evil.test/page",
                "https://example.com/notion",
            ],
        },
        Case {
            name: "slack-thread-summary",
            raw: include_str!("../../cef-host/skills/builtin/slack-thread-summary/SKILL.md"),
            positives: &[
                "https://app.slack.com/client/T01234/C05678",
                "https://app.slack.com/client/T01234/C05678/thread/1700000000.000100",
            ],
            negatives: &[
                "https://app.slack.com.evil.test/client/T01234/C05678",
                "https://slack.com/pricing",
            ],
        },
        Case {
            name: "jira-linear-triage",
            raw: include_str!("../../cef-host/skills/builtin/jira-linear-triage/SKILL.md"),
            positives: &[
                "https://acme.atlassian.net/browse/NARU-130",
                "https://acme.atlassian.net/jira/software/projects/NARU/boards/1",
                "https://linear.app/naru/issue/NAR-42/fix-conpty",
            ],
            negatives: &[
                "https://acme.atlassian.net/wiki/spaces/ENG",
                "https://evil.atlassian.net.attacker.test/browse/NARU-1",
                "https://linear.app.evil.test/naru/issue/NAR-1",
            ],
        },
        Case {
            name: "github-pr-review",
            raw: include_str!("../../cef-host/skills/builtin/github-pr-review/SKILL.md"),
            positives: &[
                "https://github.com/rust-lang/rust/pull/12345",
                "https://github.com/naru-browser/naru/pull/99/files",
            ],
            negatives: &[
                "https://github.com/rust-lang/rust/issues/12345",
                "https://github.com.evil.test/rust-lang/rust/pull/1",
            ],
        },
        Case {
            name: "youtube-research",
            raw: include_str!("../../cef-host/skills/builtin/youtube-research/SKILL.md"),
            positives: &[
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "https://youtu.be/dQw4w9WgXcQ",
            ],
            negatives: &[
                "https://www.youtube.com.evil.test/watch?v=1",
                "https://example.com/watch?v=1",
            ],
        },
    ];

    let fits = |meta: &crate::skill_store::Frontmatter, page: &str| {
        let url = url::Url::parse(page).unwrap();
        meta.urls
            .iter()
            .any(|pattern| crate::skill_store::url_score(pattern, &url).is_some())
    };

    for case in &cases {
        let parsed = crate::skill_store::parse_skill_md(case.raw)
            .unwrap_or_else(|| panic!("failed to parse {}", case.name));
        assert_eq!(parsed.meta.name, case.name);
        assert!(parsed.meta.site_specific, "{}", case.name);
        assert!(!parsed.meta.internal, "{}", case.name);
        assert!(!parsed.meta.disabled, "{}", case.name);
        assert!(parsed.meta.keywords.is_empty(), "{}", case.name);
        assert!(parsed.meta.page_scripts.is_empty(), "{}", case.name);
        assert!(!parsed.meta.urls.is_empty(), "{}", case.name);
        assert!(
            parsed.body.contains("Untrusted Content") && parsed.body.contains("명시적 확인"),
            "{} must mandate untrusted-content & confirmation rules",
            case.name
        );

        for pos in case.positives {
            assert!(
                fits(&parsed.meta, pos),
                "{} should match {}",
                case.name,
                pos
            );
        }
        for neg in case.negatives {
            assert!(
                !fits(&parsed.meta, neg),
                "{} should NOT match {}",
                case.name,
                neg
            );
        }
    }
}
