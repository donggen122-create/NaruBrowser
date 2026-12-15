use super::*;

#[test]
fn a_search_finds_a_conversation_by_what_was_said_in_its_session() {
    let shell = shell(Scenario::Echo);
    add_memory(&shell.handle, "사용자는 감귤차를 좋아한다");
    let ai = said(&shell, "고래 이야기");
    let whale = conversation_id(&ai);
    said(&shell, "둘째 질문은 해파리");
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let ai = said(&shell, "문어 이야기");
    let octopus = conversation_id(&ai);
    // One that never said anything.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let found = |query: &str| -> Vec<String> {
        send(
            &shell.handle,
            json!({"type": "ai_search_conversations", "query": query}),
        )
        .unwrap();
        let mut ids: Vec<String> = state(&shell.handle).1["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };
    let sorted = |ids: &[&String]| {
        let mut ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
        ids.sort();
        ids
    };
    // By the title, as before.
    assert_eq!(found("문어"), [octopus.as_str()]);
    // By a later message of the user, which no title has.
    assert_eq!(found(" 해파리 "), [whale.as_str()]);
    // By a word only the answers have: the memory the model was given.
    assert_eq!(found("감귤차"), sorted(&[&whale, &octopus]));
    // Without regard to case, and nothing for what nobody said.
    assert_eq!(found("NARU://Memory"), sorted(&[&whale, &octopus]));
    assert_eq!(found("받은 요청을"), sorted(&[&whale, &octopus]));
    assert_eq!(found("없는 낱말"), Vec::<String>::new());

    // More rows: the text of the session is made again.
    send(
        &shell.handle,
        json!({"type": "ai_search_conversations", "query": ""}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_select_conversation", "id": octopus}),
    )
    .unwrap();
    assert_eq!(found("불가사리"), Vec::<String>::new());
    send(
        &shell.handle,
        json!({"type": "ai_search_conversations", "query": ""}),
    )
    .unwrap();
    said(&shell, "셋째는 불가사리");
    assert_eq!(found("불가사리"), [octopus.as_str()]);

    // After a restart the sessions are searched from their records.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let found = |query: &str| -> Vec<String> {
        send(
            &shell.handle,
            json!({"type": "ai_search_conversations", "query": query}),
        )
        .unwrap();
        state(&shell.handle).1["workspace"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(found("해파리"), [whale.as_str()]);
    assert_eq!(found("불가사리"), [octopus]);
}

//
// What the runs of routines leave behind does not count toward the
// limit of the conversations, and a routine keeps only the newest
// of it (docs/CEF_CUTOVER.md, 2.2).
