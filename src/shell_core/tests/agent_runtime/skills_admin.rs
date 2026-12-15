use super::*;
use crate::agent_rt::provider::fixture::{SKILL_ANSWER, SKILL_NO_NOTICE};

const NOT_LISTED_TEXT: &str = "목록에 없는 스킬입니다. 목록을 새로 고친 뒤 다시 해 주세요.";
const BUILTIN_READ_ONLY_TEXT: &str = "내장 스킬은 고치거나 지울 수 없습니다. 복제해서 고치세요.";
const ONLY_BUILTIN_TEXT: &str = "내장 스킬만 복제할 수 있습니다.";
const ONLY_FOLDERS_TEXT: &str = "폴더 형식의 스킬만 다룰 수 있습니다.";

fn skill_text(name: &str, extra: &str) -> String {
    format!(
        "---\nname: \"{name}\"\ndescription: \"About {name}\"\n{extra}---\n\n# {name}\n\nSteps.\n"
    )
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn skills_dir(shell: &Shell) -> PathBuf {
    shell.profile.0.join("naru").join("ai").join("skills")
}

/// A core with the new runtime and the scripted `skill` model;
/// `builtin` skills are on disk before it starts.
fn start(builtin: &[(&str, String)], picks: Vec<folder_picker::Picked>) -> Shell {
    let profile = TestProfile::new();
    for (folder, text) in builtin {
        put(
            &profile
                .0
                .join("naru/ai/skills/builtin")
                .join(folder)
                .join("SKILL.md"),
            text,
        );
    }
    shell_picking(profile, Scenario::Skill, picker_of(picks))
}

fn alpha() -> String {
    skill_text(
        "alpha",
        "icon: \"https://example.com/i.png\"\nsiteSpecific: true\n\
         metadata:\n  internal: true\n\
         autoInject:\n  keywords: [report]\n  url:\n    - example.com/*\n",
    )
}

fn two_builtins() -> Vec<(&'static str, String)> {
    vec![
        ("alpha", alpha()),
        ("beta", skill_text("beta", "disabled: true\n")),
    ]
}

/// The answer of a command, or why it was refused.
fn run(shell: &Shell, command: Value) -> Result<Value, String> {
    match send_outcome(&shell.handle, command) {
        Ok(done) => Ok(fields(done)),
        Err(CommandError::Rejected { message, .. }) => Err(message),
        Err(other) => panic!("unexpected answer: {other:?}"),
    }
}

fn list(shell: &Shell) -> Vec<Value> {
    run(shell, json!({"type": "ai_skills_list"})).unwrap()["skills"]
        .as_array()
        .unwrap()
        .clone()
}

fn entry(shell: &Shell, name: &str) -> Value {
    list(shell)
        .into_iter()
        .find(|skill| skill["name"] == name)
        .unwrap_or_else(|| panic!("no skill {name}"))
}

fn path_of(answer: Value) -> String {
    answer["path"].as_str().unwrap().to_owned()
}

fn create(shell: &Shell, name: &str, keywords: Value) -> Result<Value, String> {
    run(
        shell,
        json!({"type": "ai_skills_create", "name": name,
            "description": format!("When {name} is due"),
            "instructions": "Gather the numbers.", "keywords": keywords,
            "websites": []}),
    )
}

#[test]
fn the_list_has_built_in_and_user_skills_with_their_fields_sorted_by_name() {
    let shell = start(&two_builtins(), vec![]);
    put(
        &skills_dir(&shell).join("builtin/alpha/refs/guide.txt"),
        "abc",
    );
    put(
        &skills_dir(&shell).join("user/Zeta/SKILL.md"),
        &skill_text("Zeta", ""),
    );
    put(
        &skills_dir(&shell).join("user/solo.md"),
        &skill_text("solo", ""),
    );
    let skills = list(&shell);
    let names: Vec<&str> = skills
        .iter()
        .map(|skill| skill["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alpha", "beta", "solo", "Zeta"]);
    let alpha = &skills[0];
    let path = skills_dir(&shell)
        .join("builtin")
        .join("alpha")
        .join("SKILL.md");
    assert_eq!(
        alpha,
        &json!({"name": "alpha", "description": "About alpha",
            "icon": "https://example.com/i.png", "enabled": true,
            "source": "builtin", "internal": true, "site_specific": true,
            "single_file": false, "overrides": null,
            "keywords": ["report"], "websites": ["example.com/*"],
            "path": path.to_string_lossy(),
            "folder": path.parent().unwrap().to_string_lossy(),
            "changed_ms": alpha["changed_ms"]})
    );
    assert!(alpha["changed_ms"].as_u64().unwrap() > 0);
    assert_eq!(skills[1]["enabled"], false);
    assert_eq!(skills[1]["icon"], Value::Null);
    assert_eq!(skills[2]["single_file"], true);
    assert_eq!(skills[3]["source"], "user");
    // The composer's old `/` menu has nothing to show.
    assert_eq!(
        state(&shell.handle).1["skills"],
        json!({"items": [], "import": null, "error": null})
    );
    // What lies beside the file.
    let read = run(
        &shell,
        json!({"type": "ai_skills_read", "path": path.to_string_lossy()}),
    )
    .unwrap();
    assert_eq!(read["text"], alpha_text());
    assert!(read["body"].as_str().unwrap().starts_with("\n# alpha"));
    assert!(!read["body"].as_str().unwrap().contains("description"));
    assert_eq!(
        read["files"],
        json!([{"path": "refs/guide.txt", "bytes": 3},
            {"path": "SKILL.md", "bytes": alpha_text().len()}])
    );
    assert_eq!(read["files_truncated"], false);
    shell.handle.shutdown();
}

fn alpha_text() -> String {
    alpha()
}

#[test]
fn a_folder_with_many_files_is_listed_up_to_two_hundred() {
    let shell = start(&two_builtins(), vec![]);
    let folder = skills_dir(&shell).join("builtin/alpha");
    for number in 0..205 {
        put(&folder.join("many").join(format!("f{number:03}.txt")), "x");
    }
    let read = run(
        &shell,
        json!({"type": "ai_skills_read",
            "path": folder.join("SKILL.md").to_string_lossy()}),
    )
    .unwrap();
    assert_eq!(read["files"].as_array().unwrap().len(), 200);
    assert_eq!(read["files_truncated"], true);
    // By path, with "/".
    assert_eq!(read["files"][0]["path"], "many/f000.txt");
    shell.handle.shutdown();
}

#[test]
fn a_skill_is_made_changed_switched_copied_and_deleted() {
    let shell = start(&two_builtins(), vec![]);
    // The store's refusals reach the caller as they are.
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_create", "name": "빈 지침",
                "description": "설명", "instructions": " "})
        ),
        Err("이름, 설명, 지침을 모두 입력해야 합니다.".to_owned())
    );
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_create", "name": "주소",
                "description": "설명", "instructions": "지침",
                "websites": ["https://example.com"]})
        ),
        Err(
            "웹사이트 패턴에는 http:// 같은 스킴이나 공백을 쓸 수 없습니다. \
            예: example.com/path/*"
                .to_owned()
        )
    );
    let made = path_of(create(&shell, "주간 리뷰", json!(["weekly"])).unwrap());
    assert!(Path::new(&made).starts_with(skills_dir(&shell).join("user")));
    let text = std::fs::read_to_string(&made).unwrap();
    assert!(text.contains("Gather the numbers."), "{text}");
    let item = entry(&shell, "주간 리뷰");
    assert_eq!(state(&shell.handle).1["error"], "");
    assert_eq!(item["path"], made.as_str());
    assert_eq!(item["source"], "user");
    assert_eq!(item["enabled"], true);
    assert_eq!(item["keywords"], json!(["weekly"]));
    assert_eq!(
        create(&shell, "주간 리뷰", json!([])),
        Err("같은 이름의 사용자 스킬이 이미 있습니다: 주간 리뷰".to_owned())
    );
    let read = run(&shell, json!({"type": "ai_skills_read", "path": made})).unwrap();
    assert_eq!(read["text"], text);
    assert_eq!(read["body"].as_str().unwrap().trim(), "Gather the numbers.");
    assert_eq!(read["files"].as_array().unwrap().len(), 1);

    // Switched off, then changed: it stays off.
    run(
        &shell,
        json!({"type": "ai_skills_enable", "path": made, "enabled": false}),
    )
    .unwrap();
    assert_eq!(entry(&shell, "주간 리뷰")["enabled"], false);
    assert!(std::fs::read_to_string(&made)
        .unwrap()
        .contains("disabled: true"));
    let updated = path_of(
        run(
            &shell,
            json!({"type": "ai_skills_update", "path": made, "name": "주간 점검",
                "description": "새 설명", "instructions": "새 지침",
                "keywords": ["점검"], "websites": ["example.com/*"]}),
        )
        .unwrap(),
    );
    assert!(list(&shell)
        .iter()
        .all(|skill| skill["name"] != "주간 리뷰"));
    let item = entry(&shell, "주간 점검");
    assert_eq!(item["path"], updated.as_str());
    assert_eq!(item["description"], "새 설명");
    assert_eq!(item["keywords"], json!(["점검"]));
    assert_eq!(item["websites"], json!(["example.com/*"]));
    assert_eq!(item["enabled"], false);
    run(
        &shell,
        json!({"type": "ai_skills_enable", "path": updated, "enabled": true}),
    )
    .unwrap();
    assert_eq!(entry(&shell, "주간 점검")["enabled"], true);

    // A built-in skill is switched, not changed or deleted.
    let alpha_path = path_of(json!({"path": entry(&shell, "alpha")["path"]}));
    run(
        &shell,
        json!({"type": "ai_skills_enable", "path": alpha_path, "enabled": false}),
    )
    .unwrap();
    assert_eq!(entry(&shell, "alpha")["enabled"], false);
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_update", "path": alpha_path, "name": "x",
                "description": "x", "instructions": "x"})
        ),
        Err(BUILTIN_READ_ONLY_TEXT.to_owned())
    );
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_delete", "path": alpha_path})
        ),
        Err(BUILTIN_READ_ONLY_TEXT.to_owned())
    );
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_duplicate", "path": updated})
        ),
        Err(ONLY_BUILTIN_TEXT.to_owned())
    );

    // A copy takes the place of the built-in skill.
    let copy = path_of(
        run(
            &shell,
            json!({"type": "ai_skills_duplicate", "path": alpha_path}),
        )
        .unwrap(),
    );
    assert!(Path::new(&copy).starts_with(skills_dir(&shell).join("user")));
    let names: Vec<Value> = list(&shell).iter().map(|s| s["name"].clone()).collect();
    assert_eq!(names.iter().filter(|name| **name == "alpha").count(), 1);
    let item = entry(&shell, "alpha");
    assert_eq!(item["source"], "user");
    assert_eq!(item["overrides"], "builtin");
    assert_eq!(item["path"], copy.as_str());
    // The built-in one is hidden now: its path is not listed.
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_duplicate", "path": alpha_path})
        ),
        Err(NOT_LISTED_TEXT.to_owned())
    );

    // A single file is not managed.
    let solo = skills_dir(&shell).join("user/solo.md");
    put(&solo, &skill_text("solo", ""));
    let solo = solo.to_string_lossy().into_owned();
    assert_eq!(
        run(&shell, json!({"type": "ai_skills_delete", "path": solo})),
        Err(ONLY_FOLDERS_TEXT.to_owned())
    );
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_enable", "path": solo, "enabled": false})
        ),
        Err(ONLY_FOLDERS_TEXT.to_owned())
    );

    // Deleting the copy brings the built-in skill back.
    run(&shell, json!({"type": "ai_skills_delete", "path": copy})).unwrap();
    assert!(!Path::new(&copy).exists());
    assert_eq!(entry(&shell, "alpha")["source"], "builtin");
    assert_eq!(entry(&shell, "alpha")["overrides"], Value::Null);
    run(&shell, json!({"type": "ai_skills_delete", "path": updated})).unwrap();
    assert!(list(&shell)
        .iter()
        .all(|skill| skill["name"] != "주간 점검"));
    assert_eq!(state(&shell.handle).1["error"], "");
    shell.handle.shutdown();
}

#[test]
fn project_skills_are_listed_and_read_only_for_a_registered_project() {
    let shell = start(&two_builtins(), vec![]);
    for name in ["하나", "둘"] {
        run(
            &shell,
            json!({"type": "ai_create_project", "name": name, "instructions": ""}),
        )
        .unwrap();
    }
    let projects = state(&shell.handle).1["workspace"]["projects"].clone();
    let first = projects[0]["id"].as_str().unwrap().to_owned();
    let second = projects[1]["id"].as_str().unwrap().to_owned();
    let folder = |id: &str| shell.profile.0.join("naru/ai/projects").join(id);
    let mine = folder(&first).join(".agents/skills/mine/SKILL.md");
    let other = folder(&second).join(".agents/skills/other/SKILL.md");
    put(&mine, &skill_text("mine", ""));
    put(&other, &skill_text("other", ""));
    put(&mine.parent().unwrap().join("refs/a.txt"), "abc");
    let mine_path = mine.to_string_lossy().into_owned();
    let other_path = other.to_string_lossy().into_owned();

    let listed = run(
        &shell,
        json!({"type": "ai_skills_list", "project_id": first}),
    )
    .unwrap();
    let names: Vec<&Value> = listed["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| &skill["name"])
        .collect();
    assert_eq!(names, ["mine"]);
    assert_eq!(listed["skills"][0]["source"], "project");
    assert_eq!(listed["skills"][0]["project_id"], first);
    // The account view is unchanged and never shows or reads them.
    assert!(list(&shell).iter().all(|skill| skill["name"] != "mine"));
    assert!(run(&shell, json!({"type": "ai_skills_read", "path": mine_path})).is_err());
    let read = run(
        &shell,
        json!({"type": "ai_skills_read", "path": mine_path, "project_id": first}),
    )
    .unwrap();
    assert!(read["text"].as_str().unwrap().contains("# mine"));
    assert_eq!(read["files"][0]["path"], "refs/a.txt");
    // Another project's file, an account skill and a bad id are refused.
    let alpha = skills_dir(&shell).join("builtin/alpha/SKILL.md");
    for path in [other_path.clone(), alpha.to_string_lossy().into_owned()] {
        assert!(run(
            &shell,
            json!({"type": "ai_skills_read", "path": path, "project_id": first})
        )
        .is_err());
    }
    for id in ["abcdef", "../x", "", "a/b"] {
        assert_eq!(
            run(&shell, json!({"type": "ai_skills_list", "project_id": id})),
            Err("프로젝트를 찾을 수 없습니다.".to_owned()),
            "{id:?}"
        );
    }
    // No write takes a scope or reaches a project file.
    let before = std::fs::read_to_string(&mine).unwrap();
    for command in [
        json!({"type": "ai_skills_update", "path": mine_path, "name": "x",
            "description": "x", "instructions": "x"}),
        json!({"type": "ai_skills_update", "path": mine_path, "project_id": first,
            "name": "x", "description": "x", "instructions": "x"}),
        json!({"type": "ai_skills_delete", "path": mine_path}),
        json!({"type": "ai_skills_delete", "path": mine_path, "project_id": first}),
        json!({"type": "ai_skills_enable", "path": mine_path, "enabled": false}),
        json!({"type": "ai_skills_enable", "path": mine_path, "project_id": first,
            "enabled": false}),
        json!({"type": "ai_skills_duplicate", "path": mine_path}),
        json!({"type": "ai_skills_duplicate", "path": mine_path, "project_id": first}),
        json!({"type": "ai_skills_create", "project_id": first, "name": "x",
            "description": "x", "instructions": "x"}),
    ] {
        let answer = send_outcome(&shell.handle, command.clone());
        if command.get("project_id").is_some() {
            assert!(matches!(answer, Err(CommandError::BadCommand)), "{command}");
        } else {
            assert!(
                matches!(answer, Err(CommandError::Rejected { .. })),
                "{command}"
            );
        }
    }
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), before);
    assert!(list(&shell).iter().all(|skill| skill["name"] != "x"));
    shell.handle.shutdown();
}

#[test]
fn a_path_that_is_not_a_scanned_skill_is_refused_by_every_command_that_takes_one() {
    let shell = start(&two_builtins(), vec![]);
    let made = path_of(create(&shell, "내 스킬", json!([])).unwrap());
    let user_folder = Path::new(&made).parent().unwrap().to_path_buf();
    put(&user_folder.join("refs/note.md"), "note");
    let outside = shell.profile.0.join("밖/SKILL.md");
    put(&outside, &skill_text("밖", ""));
    let paths = [
        String::new(),
        "SKILL.md".to_owned(),
        skills_dir(&shell)
            .join("user/없음/SKILL.md")
            .to_string_lossy()
            .into_owned(),
        outside.to_string_lossy().into_owned(),
        // A file beside the skill file, and the folder.
        user_folder
            .join("refs/note.md")
            .to_string_lossy()
            .into_owned(),
        user_folder.to_string_lossy().into_owned(),
        // Another way to write a skill's own file.
        user_folder
            .join("..")
            .join(user_folder.file_name().unwrap())
            .join("SKILL.md")
            .to_string_lossy()
            .into_owned(),
    ];
    let draft = |path: &str, kind: &str| match kind {
        "update" => json!({"type": "ai_skills_update", "path": path, "name": "x",
            "description": "x", "instructions": "x"}),
        "enable" => json!({"type": "ai_skills_enable", "path": path, "enabled": false}),
        kind => json!({"type": format!("ai_skills_{kind}"), "path": path}),
    };
    for path in &paths {
        for kind in ["read", "update", "duplicate", "delete", "enable"] {
            assert_eq!(
                run(&shell, draft(path, kind)),
                Err(NOT_LISTED_TEXT.to_owned()),
                "{kind} {path:?}"
            );
        }
    }
    // Nothing was touched.
    assert!(outside.exists() && user_folder.join("refs/note.md").exists());
    assert_eq!(
        std::fs::read_to_string(&made).unwrap(),
        std::fs::read_to_string(user_folder.join("SKILL.md")).unwrap()
    );
    assert_eq!(entry(&shell, "내 스킬")["enabled"], true);
    // Only a path that is spelled differently but is the same
    // file passes: the comparison is the store's `path_key`.
    let upper = made.to_uppercase();
    assert!(run(&shell, json!({"type": "ai_skills_read", "path": upper})).is_ok());
    shell.handle.shutdown();
}

#[test]
fn only_a_folder_that_was_picked_is_imported() {
    let profile = TestProfile::new();
    let imported = profile.0.join("밖").join("가져올-스킬");
    put(&imported.join("SKILL.md"), &skill_text("가져온 스킬", ""));
    put(&imported.join("data/x.txt"), "x");
    let empty = profile.0.join("밖").join("빈-폴더");
    std::fs::create_dir_all(&empty).unwrap();
    let picks = vec![Ok(Some(imported.clone())), Ok(Some(empty.clone()))];
    let shell = shell_picking(profile, Scenario::Skill, picker_of(picks));
    let not_picked = "폴더 선택창에서 고른 폴더가 아닙니다. 폴더를 다시 골라 주세요.";
    for folder in [
        imported.to_string_lossy().into_owned(),
        "d1".to_owned(),
        String::new(),
    ] {
        assert_eq!(
            run(
                &shell,
                json!({"type": "ai_skills_import", "folder": folder})
            ),
            Err(not_picked.to_owned()),
            "{folder:?}"
        );
    }
    assert!(!skills_dir(&shell).join("user").exists());

    let folder = pick(&shell).unwrap();
    let id = folder["id"].as_str().unwrap().to_owned();
    let saved = path_of(run(&shell, json!({"type": "ai_skills_import", "folder": id})).unwrap());
    assert_eq!(
        Path::new(&saved),
        skills_dir(&shell).join("user/가져올-스킬/SKILL.md")
    );
    assert!(skills_dir(&shell)
        .join("user/가져올-스킬/data/x.txt")
        .exists());
    assert_eq!(entry(&shell, "가져온 스킬")["path"], saved.as_str());
    // The picked folder is known by its path too; the store says
    // that the skill is there already.
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_import", "folder": folder["path"]})
        ),
        Err("같은 이름의 사용자 스킬이 이미 있습니다: 가져온 스킬".to_owned())
    );
    // A picked folder without a skill is the store's refusal.
    let second = pick(&shell).unwrap();
    assert_eq!(
        run(
            &shell,
            json!({"type": "ai_skills_import", "folder": second["id"]})
        ),
        Err("폴더에 SKILL.md가 없습니다.".to_owned())
    );
    shell.handle.shutdown();
}

#[test]
fn the_new_commands_belong_to_the_new_structure_and_the_old_ones_to_the_old() {
    // The new runtime: the old commands are refused and the old
    // store is not written.
    let shell = start(&two_builtins(), vec![]);
    for command in [
        json!({"type": "ai_skill_create", "name": "옛", "instructions": "지시"}),
        json!({"type": "ai_skill_update", "name": "요약", "title": "x"}),
        json!({"type": "ai_skill_duplicate", "name": "요약"}),
        json!({"type": "ai_skill_delete", "name": "요약"}),
        json!({"type": "ai_skill_enable", "name": "요약", "enabled": false}),
        json!({"type": "ai_skill_import", "json": "{}"}),
    ] {
        assert_eq!(
            run(&shell, command.clone()),
            Err("새 실행 구조에서는 스킬을 설정의 스킬 관리에서 다룹니다. \
                이 방법으로는 바꿀 수 없습니다."
                .to_owned()),
            "{command}"
        );
    }
    assert!(!shell.profile.0.join("naru").join("skills.json").exists());
    assert_eq!(state(&shell.handle).1["skills"]["items"], json!([]));
    shell.handle.shutdown();

    // The old structure: the old commands work, the new ones are
    // refused.
    let old = shell_in(TestProfile::new(), false, None);
    assert!(!state(&old.handle).1["skills"]["items"]
        .as_array()
        .unwrap()
        .is_empty());
    run(
        &old,
        json!({"type": "ai_skill_create", "name": "옛스킬", "instructions": "지시"}),
    )
    .unwrap();
    assert!(state(&old.handle).1["skills"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == "옛스킬"));
    let path = "D:\\x\\SKILL.md";
    for command in [
        json!({"type": "ai_skills_list"}),
        json!({"type": "ai_skills_read", "path": path}),
        json!({"type": "ai_skills_create", "name": "a", "description": "a",
            "instructions": "a"}),
        json!({"type": "ai_skills_update", "path": path, "name": "a",
            "description": "a", "instructions": "a"}),
        json!({"type": "ai_skills_duplicate", "path": path}),
        json!({"type": "ai_skills_import", "folder": "d1"}),
        json!({"type": "ai_skills_delete", "path": path}),
        json!({"type": "ai_skills_enable", "path": path, "enabled": true}),
    ] {
        assert_eq!(
            run(&old, command.clone()),
            Err("스킬 관리는 새 실행 구조에서만 쓸 수 있습니다.".to_owned()),
            "{command}"
        );
    }
    assert!(!old.profile.0.join("naru/ai/skills").exists());
    old.handle.shutdown();
}

#[test]
fn the_commands_have_the_shape_the_page_sends() {
    let shell = start(&two_builtins(), vec![]);
    let path = "D:\\x\\SKILL.md";
    for command in [
        json!({"type": "ai_skills_list", "all": true}),
        json!({"type": "ai_skills_read"}),
        json!({"type": "ai_skills_read", "path": 5}),
        json!({"type": "ai_skills_read", "path": path, "extra": 1}),
        json!({"type": "ai_skills_create", "name": "a", "description": "a"}),
        json!({"type": "ai_skills_create", "name": "a", "description": "a",
            "instructions": "a", "enabled": true}),
        json!({"type": "ai_skills_create", "name": "a", "description": "a",
            "instructions": "a", "keywords": "x"}),
        json!({"type": "ai_skills_update", "name": "a", "description": "a",
            "instructions": "a"}),
        json!({"type": "ai_skills_update", "path": path, "name": "a",
            "description": "a", "instructions": "a", "websites": [1]}),
        json!({"type": "ai_skills_duplicate"}),
        json!({"type": "ai_skills_import"}),
        json!({"type": "ai_skills_import", "folder": "d1", "path": path}),
        json!({"type": "ai_skills_delete", "name": "a"}),
        json!({"type": "ai_skills_enable", "path": path}),
        json!({"type": "ai_skills_enable", "path": path, "enabled": "yes"}),
    ] {
        assert_eq!(
            send_outcome(&shell.handle, command.clone()),
            Err(CommandError::BadCommand),
            "{command}"
        );
    }
    shell.handle.shutdown();
}

/// The texts the model said, once the session is idle and there
/// are `count` of them.
fn said(shell: &Shell, count: usize) -> Vec<String> {
    let texts = |rows: Vec<Value>| -> Vec<String> {
        rows.iter()
            .filter(|row| row["role"] == "assistant")
            .map(|row| {
                row["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|part| part["type"] == "text")
                    .map(|part| part["text"].as_str().unwrap())
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty())
            .collect()
    };
    let ai = wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["workspace"]["active_id"]
                .as_str()
                .is_some_and(|id| texts(all_rows(shell, id)).len() == count)
    });
    texts(all_rows(shell, &conversation_id(&ai.1)))
}

#[test]
fn a_change_counts_from_the_very_next_message() {
    let shell = start(&two_builtins(), vec![]);
    // The list of the runtime is read and kept by this message.
    ask(&shell, "hello", false).unwrap();
    assert_eq!(said(&shell, 1), [SKILL_NO_NOTICE]);

    create(&shell, "quarterly", json!(["quarterly"])).unwrap();
    ask(&shell, "please do the quarterly report", false).unwrap();
    let answers = said(&shell, 2);
    let id = conversation_id(&state(&shell.handle).1);
    let read: Vec<Value> = all_rows(&shell, &id)
        .into_iter()
        .filter(|row| row["role"] == "toolResult" && row["toolName"] == "read_file")
        .collect();
    assert_eq!(read.len(), 1, "{answers:?}");
    assert_eq!(read[0]["isError"], false);
    let result = read[0]["content"][0]["text"].as_str().unwrap();
    assert!(result.contains("Gather the numbers."), "{result}");
    // The answer quotes the first 60 characters of what the
    // model was given.
    assert!(answers[1].starts_with(&format!("{SKILL_ANSWER}\n\n")));
    assert_eq!(
        answers[1].chars().count(),
        SKILL_ANSWER.chars().count() + 2 + 60
    );

    // Switched off, the skill is not called up any more.
    create(&shell, "monthly", json!(["monthly"])).unwrap();
    let path = entry(&shell, "monthly")["path"].clone();
    run(
        &shell,
        json!({"type": "ai_skills_enable", "path": path, "enabled": false}),
    )
    .unwrap();
    ask(&shell, "the monthly summary", false).unwrap();
    assert_eq!(said(&shell, 3)[2], SKILL_NO_NOTICE);
    shell.handle.shutdown();
}
