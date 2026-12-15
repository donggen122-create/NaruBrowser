//! The options of the model of a session (docs/CEF_R9_SESSIONS.md, 4):
//! what a request carries of them, what a model supports, where the choice
//! is kept, how it changes, and what the views tell.

use super::super::model_options::{Declared, OptionsPatch, ThinkingLevel, ThinkingLevel::*};
use super::super::provider::fixture::echo_answer;
use super::super::provider::openai::request_body;
use super::super::provider::{ProviderRequest, RequestOptions};
use super::super::runtime::{BranchRequest, SessionSettings};
use super::super::settings::SettingsPatch;
use super::*;

fn level(level: ThinkingLevel) -> OptionsPatch {
    OptionsPatch {
        thinking_level: Some(Some(level)),
        fast_mode: None,
    }
}

fn fast(on: bool) -> OptionsPatch {
    OptionsPatch {
        thinking_level: None,
        fast_mode: Some(Some(on)),
    }
}

/// What the backend would say of a model that has every level and the
/// faster tier.
fn everything() -> Declared {
    Declared {
        levels: Some(vec![Off, Minimal, Low, Medium, High, Xhigh]),
        default_level: Some(Medium),
        fast: Some(true),
    }
}

fn tell(harness: &Harness, id: &str, model_id: &str, info: Option<Declared>) {
    harness
        .runtime
        .configure(
            id,
            ModelRef {
                provider: "scripted".into(),
                id: model_id.into(),
            },
            SessionSettings {
                model_info: info,
                ..SessionSettings::default()
            },
        )
        .unwrap();
}

fn requests(harness: &Harness) -> Vec<ProviderRequest> {
    harness.provider.requests()
}

/// The `reasoning` and the `service_tier` of the body the ChatGPT adapter
/// builds for a request.
fn sent(request: &ProviderRequest) -> (Option<Value>, Option<Value>) {
    let body = request_body(request);
    (
        body.get("reasoning").cloned(),
        body.get("service_tier").cloned(),
    )
}

fn stored(dir: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join(session::SESSION_FILE)).unwrap()).unwrap()
}

#[test]
fn a_session_that_chose_nothing_sends_the_request_it_always_sent() {
    let harness = Harness::new(vec![Step::text("a"), Step::text("b")]);
    let dir = harness.session("s1");
    // The golden body is `request_body` of the adapter
    // (`a_request_without_a_chosen_option_is_byte_for_byte_the_old_one`);
    // here what the loop hands it is the default options, with every model.
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    harness.run("s1", "하나");
    let asked = requests(&harness);
    assert_eq!(asked[0].options, RequestOptions::default());
    assert_eq!(sent(&asked[0]), (None, None));
    assert!(asked[0].options.thinking_level.is_none() && !asked[0].options.fast_mode);
    // `fast_mode: false` chosen, or a level taken back, is "not chosen" for
    // the request too.
    harness
        .runtime
        .update_model_options("s1", fast(false))
        .unwrap();
    harness.run("s1", "둘");
    assert_eq!(requests(&harness)[1].options, RequestOptions::default());
    // Nothing is written to the file.
    let record = stored(&dir);
    assert!(record.get("thinking_level").is_none());
    assert_eq!(record["fast_mode"], false);
    // The debug answer says nothing of options.
    assert!(!echo_answer(&asked[0]).contains("- options:"));
}

#[test]
fn each_level_is_sent_as_the_reasoning_effort_of_the_api() {
    let wanted = [
        (Off, "none"),
        (Minimal, "minimal"),
        (Low, "low"),
        (Medium, "medium"),
        (High, "high"),
        (Xhigh, "xhigh"),
        // The model of this test does not list `max`: the level below it.
        // (A model that lists `max` is sent `max`: model_options.rs.)
        (Max, "xhigh"),
    ];
    let harness = Harness::new(wanted.iter().map(|_| Step::text("ok")).collect());
    harness.session("s1");
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    for (chosen, _) in wanted {
        harness
            .runtime
            .update_model_options("s1", level(chosen))
            .unwrap();
        harness.run("s1", "x");
    }
    let asked = requests(&harness);
    for (request, (chosen, value)) in asked.iter().zip(wanted) {
        assert_eq!(
            sent(request),
            (Some(json!({"effort": value})), None),
            "{chosen:?}"
        );
        // The echo scenario tells what the call was given.
        assert!(
            echo_answer(request).ends_with(&format!("\n- options: reasoning_effort={value}")),
            "{chosen:?}"
        );
    }
}

#[test]
fn a_level_the_model_does_not_support_goes_down_to_one_it_does() {
    let ran = |model_id: &str, info: Option<Declared>, chosen: ThinkingLevel| {
        let harness = Harness::new(vec![Step::text("ok")]);
        harness.session("s1");
        tell(&harness, "s1", model_id, info);
        harness
            .runtime
            .update_model_options("s1", level(chosen))
            .unwrap();
        harness.run("s1", "x");
        requests(&harness)[0].options.thinking_level
    };
    // A model nothing is known about: low, medium, high.
    assert_eq!(ran("unheard-of", None, Xhigh), Some(High));
    assert_eq!(ran("unheard-of", None, Max), Some(High));
    assert_eq!(ran("unheard-of", None, Medium), Some(Medium));
    assert_eq!(ran("unheard-of", None, Off), Some(Low));
    assert_eq!(ran("unheard-of", None, Minimal), Some(Low));
    // The table.
    assert_eq!(ran("gpt-5.4", None, Max), Some(Xhigh));
    // What the backend says wins over the table.
    let two = Declared {
        levels: Some(vec![Medium, High]),
        ..Declared::default()
    };
    assert_eq!(ran("gpt-5.5", Some(two.clone()), Xhigh), Some(High));
    assert_eq!(ran("gpt-5.5", Some(two.clone()), Low), Some(Medium));
    assert_eq!(ran("gpt-5.5", Some(two), Off), Some(Medium));
    let with_off = Declared {
        levels: Some(vec![Off, Medium]),
        ..Declared::default()
    };
    assert_eq!(ran("m", Some(with_off), Low), Some(Off));
}

#[test]
fn fast_mode_is_sent_only_to_a_model_that_has_it_and_only_when_chosen() {
    let tier = |info: Option<Declared>, chosen: Option<bool>| {
        let harness = Harness::new(vec![Step::text("ok")]);
        harness.session("s1");
        tell(&harness, "s1", "gpt-5.5", info);
        if let Some(on) = chosen {
            harness
                .runtime
                .update_model_options("s1", fast(on))
                .unwrap();
        }
        harness.run("s1", "x");
        let request = requests(&harness).remove(0);
        (sent(&request), echo_answer(&request))
    };
    let (body, echoed) = tier(Some(everything()), Some(true));
    assert_eq!(body, (None, Some(json!("priority"))));
    assert!(echoed.ends_with("\n- options: service_tier=priority"));
    // Level and tier together.
    let harness = Harness::new(vec![Step::text("ok")]);
    harness.session("s1");
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    harness
        .runtime
        .update_model_options(
            "s1",
            OptionsPatch {
                thinking_level: Some(Some(High)),
                fast_mode: Some(Some(true)),
            },
        )
        .unwrap();
    harness.run("s1", "x");
    let request = requests(&harness).remove(0);
    assert_eq!(
        sent(&request),
        (Some(json!({"effort": "high"})), Some(json!("priority")))
    );
    assert!(
        echo_answer(&request).ends_with("\n- options: reasoning_effort=high service_tier=priority")
    );
    // A model without the tier: treated as off. The table never offers it.
    for info in [
        None,
        Some(Declared::default()),
        Some(Declared {
            fast: Some(false),
            ..everything()
        }),
    ] {
        let (body, echoed) = tier(info, Some(true));
        assert_eq!(body, (None, None));
        assert!(!echoed.contains("- options:"));
    }
    // Chosen off, or not chosen: nothing.
    assert_eq!(tier(Some(everything()), Some(false)).0, (None, None));
    assert_eq!(tier(Some(everything()), None).0, (None, None));
}

#[test]
fn the_choice_is_kept_with_the_session_and_read_back() {
    let harness = Harness::new(vec![]);
    let dir = harness.session("s1");
    let patch = OptionsPatch {
        thinking_level: Some(Some(Xhigh)),
        fast_mode: Some(Some(true)),
    };
    harness.runtime.update_model_options("s1", patch).unwrap();
    let record = stored(&dir);
    assert_eq!(record["thinking_level"], "xhigh");
    assert_eq!(record["fast_mode"], true);
    assert_eq!(
        record["model"],
        json!({"provider": "scripted", "id": "gpt-5.5"})
    );
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(
        (summary.thinking_level, summary.fast_mode),
        (Some(Xhigh), Some(true))
    );
    // Only what is given changes.
    harness
        .runtime
        .update_model_options("s1", level(Low))
        .unwrap();
    let record = stored(&dir);
    assert_eq!(
        (
            record["thinking_level"].clone(),
            record["fast_mode"].clone()
        ),
        (json!("low"), json!(true))
    );
    // A restart reads it back.
    let harness = harness.restart(vec![]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!(
        (summary.thinking_level, summary.fast_mode),
        (Some(Low), Some(true))
    );
    // `null` takes a choice back: the field is left out of the file.
    harness
        .runtime
        .update_model_options(
            "s1",
            OptionsPatch {
                thinking_level: Some(None),
                fast_mode: Some(None),
            },
        )
        .unwrap();
    let record = stored(&dir);
    assert!(record.get("thinking_level").is_none() && record.get("fast_mode").is_none());
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!((summary.thinking_level, summary.fast_mode), (None, None));
    // The model is still the one it was.
    assert_eq!(record["model"]["id"], "gpt-5.5");
    // A change that is none writes nothing.
    let before = fs::read(dir.join(session::SESSION_FILE)).unwrap();
    harness
        .runtime
        .update_model_options("s1", OptionsPatch::default())
        .unwrap();
    assert_eq!(fs::read(dir.join(session::SESSION_FILE)).unwrap(), before);
    // Choosing the model again (`configure`) keeps the options.
    harness
        .runtime
        .update_model_options("s1", level(High))
        .unwrap();
    tell(&harness, "s1", "gpt-5.4", None);
    assert_eq!(stored(&dir)["thinking_level"], "high");
    assert_eq!(stored(&dir)["model"]["id"], "gpt-5.4");
}

#[test]
fn a_session_file_without_the_fields_is_read_as_not_chosen() {
    let harness = Harness::new(vec![Step::text("ok")]);
    let dir = harness.session("s1");
    harness
        .runtime
        .update_model_options("s1", level(High))
        .unwrap();
    // The file as the version before wrote it.
    let mut record = stored(&dir);
    let object = record.as_object_mut().unwrap();
    object.remove("thinking_level").unwrap();
    object.remove("fast_mode");
    fs::write(dir.join(session::SESSION_FILE), record.to_string()).unwrap();
    let harness = harness.restart(vec![Step::text("ok")]);
    let summary = harness.runtime.summary("s1").unwrap();
    assert_eq!((summary.thinking_level, summary.fast_mode), (None, None));
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    harness.run("s1", "x");
    assert_eq!(requests(&harness)[0].options, RequestOptions::default());
}

#[test]
fn a_new_conversation_starts_from_the_account_default() {
    let harness = Harness::new(vec![Step::text("ok")]);
    // Nothing chosen: the new session has nothing.
    harness.session("early");
    let summary = harness.runtime.summary("early").unwrap();
    assert_eq!((summary.thinking_level, summary.fast_mode), (None, None));
    let view = harness
        .runtime
        .update_agent_settings(SettingsPatch {
            default_thinking_level: Some(Some(High)),
            default_fast_mode: Some(Some(true)),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(
        (view.default_thinking_level, view.default_fast_mode),
        (Some(High), Some(true))
    );
    assert_eq!(
        serde_json::to_value(&view).unwrap()["default_thinking_level"],
        "high"
    );
    // The file of the account has it, and a restart reads it.
    let account = Harness::account_root(&harness.root);
    let file: Value =
        serde_json::from_slice(&fs::read(account.join("agent-settings.json")).unwrap()).unwrap();
    assert_eq!(file["default_thinking_level"], "high");
    assert_eq!(file["default_fast_mode"], true);
    let dir = harness.session("late");
    let record = stored(&dir);
    assert_eq!(
        (
            record["thinking_level"].clone(),
            record["fast_mode"].clone()
        ),
        (json!("high"), json!(true))
    );
    // A session that exists is not touched by a change of the default.
    let summary = harness.runtime.summary("early").unwrap();
    assert_eq!((summary.thinking_level, summary.fast_mode), (None, None));
    tell(&harness, "late", "gpt-5.5", Some(everything()));
    harness.run("late", "x");
    assert_eq!(
        sent(&requests(&harness)[0]),
        (Some(json!({"effort": "high"})), Some(json!("priority")))
    );
    // The session has its own choice from then on.
    harness
        .runtime
        .update_model_options("late", level(Low))
        .unwrap();
    harness
        .runtime
        .update_agent_settings(SettingsPatch {
            default_thinking_level: Some(None),
            default_fast_mode: Some(None),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(
        harness.runtime.summary("late").unwrap().thinking_level,
        Some(Low)
    );
    let view = harness.runtime.settings_view();
    assert_eq!(
        (view.default_thinking_level, view.default_fast_mode),
        (None, None)
    );
    let file: Value =
        serde_json::from_slice(&fs::read(account.join("agent-settings.json")).unwrap()).unwrap();
    assert!(file.get("default_thinking_level").is_none());
    let dir = harness.session("last");
    assert!(stored(&dir).get("thinking_level").is_none());
}

#[test]
fn a_change_during_a_run_applies_from_the_next_call_without_restarting_it() {
    let gate = Gate::new();
    let harness = Harness::new(vec![
        Step::tool_call("c1", "track", json!({"name": "a"})).gated(&gate),
        Step::text("fertig"),
    ]);
    harness.session("s1");
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    harness.prompt("s1", "go");
    gate.wait_reached();
    assert!(harness.runtime.summary("s1").unwrap().run_id.is_some());
    harness
        .runtime
        .update_model_options(
            "s1",
            OptionsPatch {
                thinking_level: Some(Some(High)),
                fast_mode: Some(Some(true)),
            },
        )
        .unwrap();
    // The run is the same one, and it goes on.
    let run_id = harness.runtime.summary("s1").unwrap().run_id;
    assert!(run_id.is_some());
    gate.release();
    harness.wait("s1");
    let asked = requests(&harness);
    assert_eq!(asked.len(), 2);
    // The call that was under way has what it was given; the next one has
    // the new values.
    assert_eq!(asked[0].options, RequestOptions::default());
    assert_eq!(asked[1].options.thinking_level, Some(High));
    assert!(asked[1].options.fast_mode);
    assert_eq!(
        harness
            .event_names()
            .iter()
            .filter(|name| **name == "agent_start")
            .count(),
        1
    );
}

#[test]
fn the_view_of_a_session_and_of_the_settings_tell_the_choice() {
    let harness = Harness::new(vec![]);
    harness.session("s1");
    let summary = serde_json::to_value(harness.runtime.summary("s1").unwrap()).unwrap();
    assert_eq!(summary["thinking_level"], Value::Null);
    assert_eq!(summary["fast_mode"], Value::Null);
    // The runtime does not know the model list: the core fills this in.
    assert_eq!(summary["effective_thinking_level"], Value::Null);
    harness
        .runtime
        .update_model_options("s1", level(Max))
        .unwrap();
    let summary = serde_json::to_value(harness.runtime.summary("s1").unwrap()).unwrap();
    assert_eq!(summary["thinking_level"], "max");
    let view = serde_json::to_value(harness.runtime.settings_view()).unwrap();
    assert_eq!(view["default_thinking_level"], Value::Null);
    assert_eq!(view["default_fast_mode"], Value::Null);
}

#[test]
fn a_branch_takes_the_choice_with_the_model_and_an_edit_runs_with_the_current_one() {
    let harness = Harness::new(vec![Step::text("가"), Step::text("나"), Step::text("다")]);
    harness.session("s1");
    tell(&harness, "s1", "gpt-5.5", Some(everything()));
    harness
        .runtime
        .update_model_options(
            "s1",
            OptionsPatch {
                thinking_level: Some(Some(Low)),
                fast_mode: Some(Some(true)),
            },
        )
        .unwrap();
    harness.run("s1", "첫 질문");
    let rows = harness.rows("s1");
    let answer = rows.iter().find(|row| row["role"] == "assistant").unwrap()["id"]
        .as_u64()
        .unwrap();
    let info = harness
        .runtime
        .branch_session(
            "s1",
            answer,
            BranchRequest {
                new_id: "s2",
                project_id: None,
                parent_title: "t",
            },
        )
        .unwrap();
    let copy = stored(&info.dir);
    assert_eq!(copy["thinking_level"], "low");
    assert_eq!(copy["fast_mode"], true);
    assert_eq!(
        copy["model"],
        json!({"provider": "scripted", "id": "gpt-5.5"})
    );
    // Changing the branch does not change the source.
    harness
        .runtime
        .update_model_options("s2", level(High))
        .unwrap();
    assert_eq!(
        harness.runtime.summary("s1").unwrap().thinking_level,
        Some(Low)
    );
    // An edit of a message runs with what the session has now.
    harness
        .runtime
        .update_model_options("s1", level(Xhigh))
        .unwrap();
    let first_user = rows.iter().find(|row| row["role"] == "user").unwrap()["id"]
        .as_u64()
        .unwrap();
    harness
        .runtime
        .edit_user_message("s1", first_user, "고친 질문")
        .unwrap();
    harness.wait("s1");
    let asked = requests(&harness);
    assert_eq!(asked[0].options.thinking_level, Some(Low));
    assert_eq!(asked.last().unwrap().options.thinking_level, Some(Xhigh));
    assert!(asked.last().unwrap().options.fast_mode);
}
