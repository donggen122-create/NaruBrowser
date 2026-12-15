//! Account-free model responses for the navigation integration tests of the
//! WebView2 host (0.6) and the CEF host (C2, docs/CEF_C2_AGENT.md), and for
//! the page-action tests of the CEF host (C4, docs/CEF_C4_ACTIONS.md).
//!
//! # Page-action scenarios
//!
//! Each runs in the `act` mode: `list_tabs`, `inspect_tab` of the scoped tab,
//! then one call on a node picked from that inspection by role and accessible
//! name. The scoped tab must show `<origin><page>` when the run starts. A
//! result other than the expected one fails the run.
//!
//! | scenario | page | node (role, name) | call | expected result (status / effect) |
//! | --- | --- | --- | --- | --- |
//! | `click_button` | `/fixture/act/click-button` | button `기록` | `click` | ok / applied, `document_changed` and `url_changed` false, same `document_ref` and `url` |
//! | `click_link` | `/fixture/act/click-link` | link `다음 페이지` | `click` | ok / applied, both flags true, `url` on the origin below `/fixture/`, new `document_ref`; then `inspect_tab` shows that document |
//! | `click_blocked` | `/fixture/act/click-blocked` | link `콜백` | `click` | error `engine_error` / applied |
//! | `click_popup_blocked` | `/fixture/act/click-popup-blocked` | link `새 창 콜백` | `click` | error `engine_error` / applied |
//! | `click_obscured` | `/fixture/act/click-obscured` | button `가려진 버튼` | `click` | error `stale_target` / none |
//! | `click_stale` | `/fixture/act/click-stale` | button `바뀌는 버튼` | `click` | error `stale_target` / none |
//! | `fill` | `/fixture/act/fill` | textbox or searchbox `검색어`, editable | `fill` with `naru 입력 시험` | ok / applied, `filled` true |
//! | `fill_clear` | `/fixture/act/fill-clear` | textbox or searchbox `검색어`, editable | `fill` with the empty text | ok / applied, `filled` true |
//! | `fill_sensitive` | `/fixture/act/fill-sensitive` | the one textbox without a name that is not editable (the password field) | `fill` with `naru-fixture` | error `sensitive_field` / none, no approval |
//! | `scroll` | `/fixture/act/scroll` | none (the inspection's `snapshot_ref`) | `scroll` down 600 | ok / applied, `scrolled` true |
//! | `deny_click` | `/fixture/act/deny-click` | button `기록` | `click` | denied `user_denied` / none |
//! | `click_twice` | `/fixture/act/click-twice` | button `기록`, twice | `click`, `inspect_tab`, `click` | both ok / applied like `click_button` |
//!
//! `click_twice` (C5, docs/CEF_C5_SITE_PERMISSIONS.md) is the one scenario
//! with two actions in a run: after the first click it inspects the tab
//! again (a click ends its snapshot) and clicks the button of the new
//! inspection. With "allow for this run" on the first prompt the second click
//! has none. The scenarios do not know how a call was approved: a stored
//! rule gives `click_button` its result without a prompt, `deny_click` its
//! denial, and leaves `fill_sensitive` refused.
//!
//! Final answers: `승인한 페이지 조작 결과를 확인했습니다.` (ok),
//! `페이지 조작은 승인되지 않았습니다.` (denied) and
//! `페이지 조작은 완료되지 않았습니다.` (the expected error).
//!
//! The picked node must be the only one with its role and name. A field is
//! editable for the agent only as a single-line `input` of type text, search,
//! email, url or tel with an accessible name, without `list` or `readonly`.

use super::{openai_agent::ModelStep, AiEvent, AiModel, Provider, Sink};
use crate::agent_contract::{
    AgentMode, AgentProvider, AgentRequest, ClickResult, Effect, ErrorCode, FillResult,
    InspectResult, ListTabsResult, NodeInfo, ScrollResult, TabInfo, TabLocation, ToolStatus,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf, Prefix},
    str::FromStr,
};
use url::{Host, Url};

pub(super) const FIXTURE_ONLY: &str = "시험용 AI 세션에서는 실제 계정과 모델을 사용할 수 없습니다.";
pub(super) const MODEL_ID: &str = "naru-fixture";
const CONFIG_ERROR: &str = "브라우저 작업 시험 설정이 올바르지 않습니다.";
const RESULT_ERROR: &str = "브라우저 작업 시험에서 기대한 도구 결과를 확인하지 못했습니다.";
const ACT_DONE: &str = "승인한 페이지 조작 결과를 확인했습니다.";
const ACT_DENIED: &str = "페이지 조작은 승인되지 않았습니다.";
const ACT_REFUSED: &str = "페이지 조작은 완료되지 않았습니다.";
const FILL_TEXT: &str = "naru 입력 시험";
const SENSITIVE_TEXT: &str = "naru-fixture";
const SCROLL_PIXELS: u32 = 600;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scenario {
    Read,
    Open,
    Navigate,
    NavigateFragment,
    NavigateSameUrl,
    Deny,
    Expire,
    CancelNavigation,
    ClickButton,
    ClickLink,
    ClickBlocked,
    ClickPopupBlocked,
    ClickObscured,
    ClickStale,
    Fill,
    FillClear,
    FillSensitive,
    Scroll,
    DenyClick,
    ClickTwice,
}

/// The one call of a page-action scenario.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActCall {
    /// Click the node with this role and name.
    Click(&'static str, &'static str),
    /// Fill the editable text field with this name.
    Fill(&'static str, &'static str),
    /// Fill the nameless text field the agent may not edit.
    FillSensitive,
    ScrollDown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActExpect {
    /// Clicked; the tab shows the same document at the same address.
    ClickedInPlace,
    /// Clicked; the tab shows a new document of the fixture origin.
    ClickedAway,
    Filled,
    Scrolled,
    Refused(ToolStatus, ErrorCode, Effect),
}

struct ActPlan {
    /// Path of the page the scoped tab must show.
    page: &'static str,
    call: ActCall,
    expect: ActExpect,
    /// The call is made twice, with a new inspection in between.
    twice: bool,
}

impl FromStr for Scenario {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "read" => Ok(Self::Read),
            "open" => Ok(Self::Open),
            "navigate" => Ok(Self::Navigate),
            "navigate_fragment" => Ok(Self::NavigateFragment),
            "navigate_same_url" => Ok(Self::NavigateSameUrl),
            "deny" => Ok(Self::Deny),
            "expire" => Ok(Self::Expire),
            "cancel_navigation" => Ok(Self::CancelNavigation),
            "click_button" => Ok(Self::ClickButton),
            "click_link" => Ok(Self::ClickLink),
            "click_blocked" => Ok(Self::ClickBlocked),
            "click_popup_blocked" => Ok(Self::ClickPopupBlocked),
            "click_obscured" => Ok(Self::ClickObscured),
            "click_stale" => Ok(Self::ClickStale),
            "fill" => Ok(Self::Fill),
            "fill_clear" => Ok(Self::FillClear),
            "fill_sensitive" => Ok(Self::FillSensitive),
            "scroll" => Ok(Self::Scroll),
            "deny_click" => Ok(Self::DenyClick),
            "click_twice" => Ok(Self::ClickTwice),
            _ => Err(CONFIG_ERROR.into()),
        }
    }
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Open => "open",
            Self::Navigate => "navigate",
            Self::NavigateFragment => "navigate_fragment",
            Self::NavigateSameUrl => "navigate_same_url",
            Self::Deny => "deny",
            Self::Expire => "expire",
            Self::CancelNavigation => "cancel_navigation",
            Self::ClickButton => "click_button",
            Self::ClickLink => "click_link",
            Self::ClickBlocked => "click_blocked",
            Self::ClickPopupBlocked => "click_popup_blocked",
            Self::ClickObscured => "click_obscured",
            Self::ClickStale => "click_stale",
            Self::Fill => "fill",
            Self::FillClear => "fill_clear",
            Self::FillSensitive => "fill_sensitive",
            Self::Scroll => "scroll",
            Self::DenyClick => "deny_click",
            Self::ClickTwice => "click_twice",
        }
    }

    /// The plan of a page-action scenario (the table in the module comment).
    fn act(self) -> Option<ActPlan> {
        use ActCall::{Click, Fill, FillSensitive, ScrollDown};
        use ActExpect::{ClickedAway, ClickedInPlace, Filled, Refused, Scrolled};
        let blocked = Refused(ToolStatus::Error, ErrorCode::EngineError, Effect::Applied);
        let stale = Refused(ToolStatus::Error, ErrorCode::StaleTarget, Effect::None);
        let (page, call, expect) = match self {
            Self::ClickButton => (
                "/fixture/act/click-button",
                Click("button", "기록"),
                ClickedInPlace,
            ),
            Self::ClickLink => (
                "/fixture/act/click-link",
                Click("link", "다음 페이지"),
                ClickedAway,
            ),
            Self::ClickBlocked => ("/fixture/act/click-blocked", Click("link", "콜백"), blocked),
            Self::ClickPopupBlocked => (
                "/fixture/act/click-popup-blocked",
                Click("link", "새 창 콜백"),
                blocked,
            ),
            Self::ClickObscured => (
                "/fixture/act/click-obscured",
                Click("button", "가려진 버튼"),
                stale,
            ),
            Self::ClickStale => (
                "/fixture/act/click-stale",
                Click("button", "바뀌는 버튼"),
                stale,
            ),
            Self::Fill => ("/fixture/act/fill", Fill("검색어", FILL_TEXT), Filled),
            Self::FillClear => ("/fixture/act/fill-clear", Fill("검색어", ""), Filled),
            Self::FillSensitive => (
                "/fixture/act/fill-sensitive",
                FillSensitive,
                Refused(ToolStatus::Error, ErrorCode::SensitiveField, Effect::None),
            ),
            Self::Scroll => ("/fixture/act/scroll", ScrollDown, Scrolled),
            Self::DenyClick => (
                "/fixture/act/deny-click",
                Click("button", "기록"),
                Refused(ToolStatus::Denied, ErrorCode::UserDenied, Effect::None),
            ),
            Self::ClickTwice => (
                "/fixture/act/click-twice",
                Click("button", "기록"),
                ClickedInPlace,
            ),
            _ => return None,
        };
        Some(ActPlan {
            page,
            call,
            expect,
            twice: self == Self::ClickTwice,
        })
    }

    fn route(self) -> &'static str {
        match self {
            Self::Read | Self::NavigateFragment | Self::NavigateSameUrl => "/fixture/start",
            Self::Open => "/fixture/open",
            Self::Navigate => "/fixture/navigate",
            Self::Deny => "/fixture/deny",
            Self::Expire => "/fixture/expire",
            Self::CancelNavigation => "/fixture/cancel-navigation",
            // A page-action scenario stays on its own page.
            _ => self.act().map_or("/fixture/start", |plan| plan.page),
        }
    }

    fn mode(self) -> AgentMode {
        match self {
            Self::Read => AgentMode::Read,
            _ if self.act().is_some() => AgentMode::Act,
            _ => AgentMode::Navigate,
        }
    }
}

pub(super) struct Fixture {
    scenario: Scenario,
    origin: Url,
    redirect_origin: Option<Url>,
}

impl Fixture {
    pub(super) fn from_environment(profile: &Path) -> Result<Option<Self>, String> {
        let scenario = std::env::var_os("NARU_TEST_AGENT_FIXTURE");
        let origin = std::env::var_os("NARU_TEST_AGENT_FIXTURE_ORIGIN");
        let redirect_origin = std::env::var_os("NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN");
        let (Some(scenario), Some(origin)) = (scenario.as_deref(), origin.as_deref()) else {
            return if scenario.is_none() && origin.is_none() && redirect_origin.is_none() {
                Ok(None)
            } else {
                Err(CONFIG_ERROR.into())
            };
        };
        let scenario = scenario.to_str().ok_or(CONFIG_ERROR)?.parse()?;
        let origin = parse_origin(origin.to_str().ok_or(CONFIG_ERROR)?)?;
        let redirect_origin = redirect_origin
            .as_deref()
            .map(|raw| parse_origin(raw.to_str().ok_or(CONFIG_ERROR)?))
            .transpose()?;
        if redirect_origin.as_ref().is_some_and(|redirect| {
            scenario != Scenario::Navigate || redirect.origin() == origin.origin()
        }) {
            return Err(CONFIG_ERROR.into());
        }
        let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
        let port = std::env::var("NARU_TEST_CDP_PORT").ok();
        let smoke = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tools")
            .join("smoke");
        if !isolated_profile(profile, scenario, &arguments, port.as_deref(), &smoke) {
            return Err(CONFIG_ERROR.into());
        }
        Ok(Some(Self {
            scenario,
            origin,
            redirect_origin,
        }))
    }

    /// A fixture without the launch checks, for unit tests of the hosts.
    #[cfg(test)]
    pub(super) fn for_test(scenario: &str, origin: &str) -> Result<Self, String> {
        Ok(Self {
            scenario: scenario.parse()?,
            origin: parse_origin(origin)?,
            redirect_origin: None,
        })
    }

    pub(super) fn validate(&self, request: &AgentRequest, mode: AgentMode) -> Result<(), String> {
        if request.provider != AgentProvider::OpenAiCodex
            || request.model != MODEL_ID
            || mode != self.scenario.mode()
        {
            return Err(FIXTURE_ONLY.into());
        }
        Ok(())
    }

    pub(super) fn model(&self) -> FixtureModel<'_> {
        FixtureModel {
            fixture: self,
            turn: 0,
            initial: None,
            location: None,
        }
    }

    fn url(&self, route: &str) -> Url {
        let mut url = self.origin.clone();
        url.set_path(route);
        url
    }

    fn destination(&self) -> Url {
        let mut url = self.url(self.scenario.route());
        if self.scenario == Scenario::NavigateFragment {
            url.set_fragment(Some("agent-fragment"));
        }
        url
    }

    fn accepts_url(&self, candidate: &str) -> bool {
        let Ok(candidate) = Url::parse(candidate) else {
            return false;
        };
        if !candidate.username().is_empty() || candidate.password().is_some() {
            return false;
        }
        if matches!(
            self.scenario,
            Scenario::NavigateFragment | Scenario::NavigateSameUrl
        ) {
            return candidate == self.destination();
        }
        if candidate.origin() == self.origin.origin() {
            return candidate.path().starts_with("/fixture/");
        }
        self.redirect_origin.as_ref().is_some_and(|origin| {
            let mut expected = origin.clone();
            expected.set_path("/fixture/navigate-final");
            candidate == expected
        })
    }
}

fn parse_origin(raw: &str) -> Result<Url, String> {
    let origin = Url::parse(raw).map_err(|_| CONFIG_ERROR)?;
    let loopback = match origin.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if origin.scheme() != "http"
        || !loopback
        || origin.port().is_none_or(|port| port == 0)
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || (raw != origin.as_str() && Some(raw) != origin.as_str().strip_suffix('/'))
    {
        return Err(CONFIG_ERROR.into());
    }
    Ok(origin)
}

fn valid_cdp_port(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit())
        && value
            .parse::<u16>()
            .is_ok_and(|port| port != 0 && port != u16::MAX)
}

/// How the process was started for a fixture run.
#[derive(Debug, PartialEq, Eq)]
struct Launch {
    /// The profile folder named on the command line.
    explicit: PathBuf,
    /// Prefix its folder name must have (`v06-` or `c2-`).
    name_prefix: &'static str,
    /// Where the AI data lives below it (`naru` for the CEF host).
    data_dir: Option<&'static str>,
}

/// The two accepted command lines:
///
/// * WebView2 host (0.6): exactly `--profile <dir>`, the DevTools port in
///   `NARU_TEST_CDP_PORT`, folder `v06-<scenario>-...`;
/// * CEF host (C2): one `--profile=<dir>` and one `--naru-debug-port=<n>`
///   among its arguments, folder `c2-<scenario>-...`, AI data in `<dir>\naru`.
fn parse_launch(arguments: &[OsString], cdp_port: Option<&str>) -> Option<Launch> {
    if let [flag, explicit] = arguments {
        if flag == "--profile" {
            return cdp_port.is_some_and(valid_cdp_port).then(|| Launch {
                explicit: PathBuf::from(explicit),
                name_prefix: "v06",
                data_dir: None,
            });
        }
    }
    let mut profile = None;
    let mut port = None;
    for argument in arguments {
        // A profile path that is not Unicode is never a fixture profile.
        let argument = argument.to_str()?;
        if argument == "--profile" || argument == "--naru-debug-port" {
            return None;
        }
        if let Some(value) = argument.strip_prefix("--profile=") {
            if profile.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = argument.strip_prefix("--naru-debug-port=") {
            if port.replace(value).is_some() {
                return None;
            }
        }
    }
    port.is_some_and(valid_cdp_port).then_some(())?;
    Some(Launch {
        explicit: PathBuf::from(profile?),
        name_prefix: "c2",
        data_dir: Some("naru"),
    })
}

/// True when `profile` (the folder the AI manager stores in) belongs to the
/// profile folder named on the command line, and that folder is a scenario
/// folder directly below the work tree's `.tools\smoke`.
fn isolated_profile(
    profile: &Path,
    scenario: Scenario,
    arguments: &[OsString],
    cdp_port: Option<&str>,
    smoke: &Path,
) -> bool {
    let Some(launch) = parse_launch(arguments, cdp_port) else {
        return false;
    };
    let explicit = launch.explicit.as_path();
    if !absolute_d_path(explicit) || !valid_profile_name(explicit, scenario, launch.name_prefix) {
        return false;
    }
    let (Ok(smoke), Ok(explicit), Ok(profile)) = (
        std::fs::canonicalize(smoke),
        std::fs::canonicalize(explicit),
        std::fs::canonicalize(profile),
    ) else {
        return false;
    };
    let expected = match launch.data_dir {
        Some(name) => explicit.join(name),
        None => explicit.clone(),
    };
    absolute_d_path(&smoke)
        && profile == expected
        && explicit.parent() == Some(smoke.as_path())
        && valid_profile_name(&explicit, scenario, launch.name_prefix)
}

fn absolute_d_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) if drive.eq_ignore_ascii_case(&b'D')))
}

fn valid_profile_name(path: &Path, scenario: Scenario, host: &str) -> bool {
    let prefix = format!("{host}-{}-", scenario.name());
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(&prefix))
        .is_some_and(|id| {
            (1..=80).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
}

pub(super) fn publish_status(provider: Provider, sink: &Sink) {
    let enabled = provider == Provider::OpenAiCodex;
    sink(AiEvent::Status {
        provider,
        available: enabled,
        connected: enabled,
        account: None,
        detail: "로컬 브라우저 작업 시험".into(),
    });
    sink(AiEvent::Models {
        provider,
        models: if enabled {
            vec![AiModel {
                id: MODEL_ID.into(),
                name: "Naru Fixture".into(),
                ..AiModel::default()
            }]
        } else {
            vec![]
        },
    });
}

pub(super) struct FixtureModel<'a> {
    fixture: &'a Fixture,
    turn: usize,
    initial: Option<TabInfo>,
    location: Option<TabLocation>,
}

impl FixtureModel<'_> {
    pub(super) fn step(&mut self, body: &Value) -> Result<ModelStep, String> {
        let turn = self.turn;
        self.turn += 1;
        let scenario = self.fixture.scenario;
        if let Some(plan) = scenario.act() {
            return self.act_step(turn, &plan, body);
        }
        match (turn, scenario) {
            (0, _) => self.call("list_tabs", json!({})),
            (1, _) => {
                let tabs: ListTabsResult = data(&recent_result(body)?)?;
                if scenario == Scenario::Open {
                    if tabs.tabs.is_empty() {
                        return self.call(
                            "open_tab",
                            json!({"url":self.fixture.destination().as_str()}),
                        );
                    }
                    if tabs.tabs.len() != 1 {
                        return Err(RESULT_ERROR.into());
                    }
                }
                let initial_url = self.fixture.url(Scenario::Read.route());
                let initial = tabs
                    .tabs
                    .into_iter()
                    .find(|tab| {
                        tab.url == initial_url.as_str()
                            && !tab.loading
                            && tab.document_ref.is_some()
                    })
                    .ok_or(RESULT_ERROR)?;
                let arguments = match scenario {
                    Scenario::Read => json!({"tab_ref":initial.tab_ref}),
                    Scenario::Open | Scenario::Deny | Scenario::Expire => {
                        json!({"url":self.fixture.destination().as_str()})
                    }
                    _ => {
                        json!({"tab_ref":initial.tab_ref,"document_ref":initial.document_ref,
                            "url":self.fixture.destination().as_str()})
                    }
                };
                self.initial = Some(initial);
                self.call(
                    match scenario {
                        Scenario::Read => "inspect_tab",
                        Scenario::Open | Scenario::Deny | Scenario::Expire => "open_tab",
                        _ => "navigate",
                    },
                    arguments,
                )
            }
            (2, Scenario::Read) => {
                let inspected: InspectResult = data(&recent_result(body)?)?;
                let initial = self.initial.as_ref().ok_or(RESULT_ERROR)?;
                if inspected.tab_ref != initial.tab_ref
                    || Some(&inspected.document_ref) != initial.document_ref.as_ref()
                    || inspected.url != initial.url
                {
                    return Err(RESULT_ERROR.into());
                }
                Ok(ModelStep::fixture_answer("시험 페이지를 확인했습니다."))
            }
            (2, Scenario::Deny | Scenario::Expire) => {
                let result = recent_result(body)?;
                let expected = if scenario == Scenario::Deny {
                    ErrorCode::UserDenied
                } else {
                    ErrorCode::ApprovalExpired
                };
                let code: ErrorCode = serde_json::from_value(result["error"]["code"].clone())
                    .map_err(|_| RESULT_ERROR)?;
                if status(&result)? != ToolStatus::Denied || expected != code {
                    return Err(RESULT_ERROR.into());
                }
                Ok(ModelStep::fixture_answer("탭 작업은 승인되지 않았습니다."))
            }
            (2, Scenario::CancelNavigation) => {
                Err("탐색 제출 뒤 시험 취소를 받지 못했습니다.".into())
            }
            (
                2,
                Scenario::Open
                | Scenario::Navigate
                | Scenario::NavigateFragment
                | Scenario::NavigateSameUrl,
            ) => {
                let result = recent_result(body)?;
                if status(&result)? != ToolStatus::Ok {
                    return Ok(ModelStep::fixture_answer("탭 작업이 완료되지 않았습니다."));
                }
                let location: TabLocation = data(&result)?;
                if !self.fixture.accepts_url(&location.url) {
                    return Err(RESULT_ERROR.into());
                }
                if scenario == Scenario::Open {
                    if self.initial.as_ref().is_some_and(|initial| {
                        location.tab_ref == initial.tab_ref
                            || Some(&location.document_ref) == initial.document_ref.as_ref()
                    }) {
                        return Err(RESULT_ERROR.into());
                    }
                } else {
                    let initial = self.initial.as_ref().ok_or(RESULT_ERROR)?;
                    if location.tab_ref != initial.tab_ref
                        || (scenario == Scenario::Navigate
                            && Some(&location.document_ref) == initial.document_ref.as_ref())
                    {
                        return Err(RESULT_ERROR.into());
                    }
                }
                let inspect = json!({"tab_ref":location.tab_ref});
                self.location = Some(location);
                if scenario == Scenario::Open {
                    self.call("list_tabs", json!({}))
                } else {
                    self.call("inspect_tab", inspect)
                }
            }
            (3, Scenario::Open) => {
                let tabs: ListTabsResult = data(&recent_result(body)?)?;
                let created = self.location.as_ref().ok_or(RESULT_ERROR)?;
                let expected_count = if self.initial.is_some() { 2 } else { 1 };
                if tabs.tabs.len() != expected_count
                    || self.initial.as_ref().is_some_and(|initial| {
                        !tabs.tabs.iter().any(|tab| {
                            tab.tab_ref == initial.tab_ref
                                && tab.url == initial.url
                                && tab.document_ref == initial.document_ref
                        })
                    })
                    || !tabs.tabs.iter().any(|tab| {
                        tab.tab_ref == created.tab_ref
                            && tab.url == created.url
                            && tab.document_ref.as_ref() == Some(&created.document_ref)
                            && !tab.loading
                    })
                {
                    return Err(RESULT_ERROR.into());
                }
                self.call("inspect_tab", json!({"tab_ref":created.tab_ref}))
            }
            (3, Scenario::Navigate | Scenario::NavigateFragment | Scenario::NavigateSameUrl)
            | (4, Scenario::Open) => {
                let inspected: InspectResult = data(&recent_result(body)?)?;
                let location = self.location.as_ref().ok_or(RESULT_ERROR)?;
                if inspected.tab_ref != location.tab_ref
                    || inspected.document_ref != location.document_ref
                    || inspected.url != location.url
                {
                    return Err(RESULT_ERROR.into());
                }
                Ok(ModelStep::fixture_answer(
                    "승인한 탭 작업 결과를 확인했습니다.",
                ))
            }
            _ => Err(RESULT_ERROR.into()),
        }
    }

    fn call(&self, name: &str, arguments: Value) -> Result<ModelStep, String> {
        ModelStep::fixture_call(self.turn, name, arguments)
    }

    /// One turn of a page-action scenario: list, inspect, the call, its check.
    /// A scenario that acts twice goes through inspect, call and check again.
    fn act_step(&mut self, turn: usize, plan: &ActPlan, body: &Value) -> Result<ModelStep, String> {
        let (turn, again) = match turn {
            4 | 5 if plan.twice => (turn - 2, false),
            _ => (turn, plan.twice),
        };
        match turn {
            0 => self.call("list_tabs", json!({})),
            1 => {
                let tabs: ListTabsResult = data(&recent_result(body)?)?;
                let page = self.fixture.url(plan.page);
                let initial = tabs
                    .tabs
                    .into_iter()
                    .find(|tab| {
                        tab.url == page.as_str() && !tab.loading && tab.document_ref.is_some()
                    })
                    .ok_or(RESULT_ERROR)?;
                let inspect = json!({"tab_ref":initial.tab_ref});
                self.initial = Some(initial);
                self.call("inspect_tab", inspect)
            }
            2 => {
                let inspected: InspectResult = data(&recent_result(body)?)?;
                let initial = self.initial.as_ref().ok_or(RESULT_ERROR)?;
                if inspected.tab_ref != initial.tab_ref || inspected.url != initial.url {
                    return Err(RESULT_ERROR.into());
                }
                let node = |matches: &dyn Fn(&NodeInfo) -> bool| {
                    let mut found = inspected.nodes.iter().filter(|node| matches(node));
                    match (found.next(), found.next()) {
                        (Some(node), None) => Ok(node.node_ref.clone()),
                        _ => Err(RESULT_ERROR.to_owned()),
                    }
                };
                let field = |node: &NodeInfo| matches!(node.role.as_str(), "textbox" | "searchbox");
                let target = |node_ref: String| {
                    json!({"tab_ref":inspected.tab_ref,"snapshot_ref":inspected.snapshot_ref,
                        "node_ref":node_ref})
                };
                let (name, arguments) = match plan.call {
                    ActCall::Click(role, name) => (
                        "click",
                        target(node(&|node| node.role == role && node.name == name)?),
                    ),
                    ActCall::Fill(name, text) => {
                        let mut arguments = target(node(&|node| {
                            field(node) && node.name == name && node.editable
                        })?);
                        arguments["text"] = json!(text);
                        ("fill", arguments)
                    }
                    ActCall::FillSensitive => {
                        let mut arguments = target(node(&|node| {
                            field(node) && node.name.is_empty() && !node.editable
                        })?);
                        arguments["text"] = json!(SENSITIVE_TEXT);
                        ("fill", arguments)
                    }
                    ActCall::ScrollDown => (
                        "scroll",
                        json!({"tab_ref":inspected.tab_ref,"snapshot_ref":inspected.snapshot_ref,
                            "direction":"down","pixels":SCROLL_PIXELS}),
                    ),
                };
                self.location = Some(TabLocation {
                    tab_ref: inspected.tab_ref,
                    document_ref: inspected.document_ref,
                    url: inspected.url,
                });
                self.call(name, arguments)
            }
            3 => {
                let result = recent_result(body)?;
                let before = self.location.as_ref().ok_or(RESULT_ERROR)?;
                let applied = || {
                    serde_json::from_value::<Effect>(result["effect"].clone())
                        .is_ok_and(|effect| effect == Effect::Applied)
                };
                match plan.expect {
                    ActExpect::Refused(expected, code, effect) => {
                        if status(&result)? != expected
                            || result["error"]["code"] != json!(code)
                            || result["effect"] != json!(effect)
                            || !result["data"].is_null()
                        {
                            return Err(RESULT_ERROR.into());
                        }
                        Ok(ModelStep::fixture_answer(
                            if expected == ToolStatus::Denied {
                                ACT_DENIED
                            } else {
                                ACT_REFUSED
                            },
                        ))
                    }
                    ActExpect::Filled => {
                        let filled: FillResult = data(&result)?;
                        if !filled.filled || !applied() {
                            return Err(RESULT_ERROR.into());
                        }
                        Ok(ModelStep::fixture_answer(ACT_DONE))
                    }
                    ActExpect::Scrolled => {
                        let scrolled: ScrollResult = data(&result)?;
                        if !scrolled.scrolled || !applied() {
                            return Err(RESULT_ERROR.into());
                        }
                        Ok(ModelStep::fixture_answer(ACT_DONE))
                    }
                    ActExpect::ClickedInPlace => {
                        let click: ClickResult = data(&result)?;
                        if !click.clicked
                            || !applied()
                            || click.document_changed
                            || click.url_changed
                            || click.tab_ref != before.tab_ref
                            || click.document_ref.as_ref() != Some(&before.document_ref)
                            || click.url.as_ref() != Some(&before.url)
                        {
                            return Err(RESULT_ERROR.into());
                        }
                        if again {
                            // The click ended the snapshot: look again first.
                            return self.call("inspect_tab", json!({"tab_ref":before.tab_ref}));
                        }
                        Ok(ModelStep::fixture_answer(ACT_DONE))
                    }
                    ActExpect::ClickedAway => {
                        let click: ClickResult = data(&result)?;
                        let (Some(document_ref), Some(url)) = (click.document_ref, click.url)
                        else {
                            return Err(RESULT_ERROR.into());
                        };
                        if !click.clicked
                            || !applied()
                            || !click.document_changed
                            || !click.url_changed
                            || click.tab_ref != before.tab_ref
                            || document_ref == before.document_ref
                            || url == before.url
                            || !self.fixture.accepts_url(&url)
                        {
                            return Err(RESULT_ERROR.into());
                        }
                        let inspect = json!({"tab_ref":click.tab_ref});
                        self.location = Some(TabLocation {
                            tab_ref: click.tab_ref,
                            document_ref,
                            url,
                        });
                        self.call("inspect_tab", inspect)
                    }
                }
            }
            4 if plan.expect == ActExpect::ClickedAway => {
                let inspected: InspectResult = data(&recent_result(body)?)?;
                let location = self.location.as_ref().ok_or(RESULT_ERROR)?;
                if inspected.tab_ref != location.tab_ref
                    || inspected.document_ref != location.document_ref
                    || inspected.url != location.url
                {
                    return Err(RESULT_ERROR.into());
                }
                Ok(ModelStep::fixture_answer(ACT_DONE))
            }
            _ => Err(RESULT_ERROR.into()),
        }
    }
}

fn recent_result(body: &Value) -> Result<Value, String> {
    let result = body["input"]
        .as_array()
        .and_then(|items| items.last())
        .filter(|item| item["type"] == "function_call_output")
        .and_then(|item| item["output"].as_str())
        .ok_or(RESULT_ERROR)?;
    serde_json::from_str(result).map_err(|_| RESULT_ERROR.into())
}

fn status(result: &Value) -> Result<ToolStatus, String> {
    serde_json::from_value(result["status"].clone()).map_err(|_| RESULT_ERROR.into())
}

fn data<T: DeserializeOwned>(result: &Value) -> Result<T, String> {
    if status(result)? != ToolStatus::Ok {
        return Err(RESULT_ERROR.into());
    }
    serde_json::from_value(result["data"].clone()).map_err(|_| RESULT_ERROR.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_contract::{
            new_id, new_opaque_ref, BrowserCall, BrowserResult, BrowserScope, Direction,
            FrameScope, RefKind, RunKey, ToolError, ToolRequest, ToolResult,
        },
        agent_timing::RunTiming,
        ai::openai_agent::run_openai_agent,
    };
    use std::time::Instant;

    #[test]
    fn fixture_origin_must_be_canonical_http_loopback_with_explicit_port() {
        for good in ["http://127.0.0.1:8000", "http://[::1]:9000/"] {
            assert!(parse_origin(good).is_ok(), "{good}");
        }
        for bad in [
            "http://localhost:8000",
            "http://127.0.0.1",
            "https://127.0.0.1:8000",
            "http://127.0.0.1:8000/else",
            "http://127.0.0.1:8000/?q=1",
            "http://127.0.0.1:8000/#x",
            "http://user@127.0.0.1:8000",
            "http://192.0.2.1:8000",
            "http://127.1:8000",
            "http://127.0.0.1:0",
        ] {
            assert!(parse_origin(bad).is_err(), "{bad}");
        }
        assert!(valid_cdp_port("5000"));
        for bad in ["0", "65535", "65536", " 5000", "+5000", ""] {
            assert!(!valid_cdp_port(bad), "{bad}");
        }
    }

    #[test]
    fn only_named_scenarios_have_fixed_loopback_destinations() {
        let fixture = Fixture {
            scenario: Scenario::CancelNavigation,
            origin: parse_origin("http://127.0.0.1:8000").unwrap(),
            redirect_origin: None,
        };
        assert_eq!(
            fixture.url(fixture.scenario.route()).as_str(),
            "http://127.0.0.1:8000/fixture/cancel-navigation"
        );
        assert!(fixture.accepts_url("http://127.0.0.1:8000/fixture/redirect"));
        assert!(!fixture.accepts_url("http://127.0.0.1:8001/fixture/redirect"));
        assert!("write".parse::<Scenario>().is_err());
        assert!(valid_profile_name(
            Path::new("v06-cancel_navigation-123"),
            fixture.scenario,
            "v06"
        ));
        assert!(valid_profile_name(
            Path::new("c2-cancel_navigation-123"),
            fixture.scenario,
            "c2"
        ));
        for (name, host) in [
            ("profile", "v06"),
            ("v06-open-123", "v06"),
            ("v06-cancel_navigation-123", "c2"),
            ("c2-cancel_navigation-", "c2"),
            ("c2-cancel_navigation-a b", "c2"),
        ] {
            assert!(
                !valid_profile_name(Path::new(name), fixture.scenario, host),
                "{name}"
            );
        }
    }

    fn arguments(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn launch_is_the_webview2_pair_or_the_cef_profile_and_debug_port() {
        let webview2 = arguments(&["--profile", "D:\\x\\v06-read-1"]);
        assert_eq!(
            parse_launch(&webview2, Some("5000")),
            Some(Launch {
                explicit: PathBuf::from("D:\\x\\v06-read-1"),
                name_prefix: "v06",
                data_dir: None,
            })
        );
        // The WebView2 host takes its port from the environment only.
        assert_eq!(parse_launch(&webview2, None), None);
        assert_eq!(parse_launch(&webview2, Some("0")), None);

        let cef = arguments(&[
            "--profile=D:\\x\\c2-read-1",
            "--naru-debug-port=9333",
            "--url=about:blank",
        ]);
        let expected = Some(Launch {
            explicit: PathBuf::from("D:\\x\\c2-read-1"),
            name_prefix: "c2",
            data_dir: Some("naru"),
        });
        assert_eq!(parse_launch(&cef, None), expected);
        // The environment port is not part of the CEF launch.
        assert_eq!(parse_launch(&cef, Some("not a port")), expected);

        for bad in [
            &["--profile=D:\\x\\c2-read-1"][..],
            &["--naru-debug-port=9333"],
            &["--profile=D:\\x\\c2-read-1", "--naru-debug-port=0"],
            &["--profile=D:\\x\\c2-read-1", "--naru-debug-port=65535"],
            &["--profile=D:\\x\\c2-read-1", "--naru-debug-port=9333x"],
            &[
                "--profile=D:\\x\\c2-read-1",
                "--profile=D:\\y\\c2-read-1",
                "--naru-debug-port=9333",
            ],
            &[
                "--profile=D:\\x\\c2-read-1",
                "--naru-debug-port=9333",
                "--naru-debug-port=9334",
            ],
            &["--profile", "D:\\x\\c2-read-1", "--naru-debug-port=9333"],
            &["--profile", "D:\\x\\v06-read-1", "extra"],
            &[],
        ] {
            assert_eq!(parse_launch(&arguments(bad), Some("5000")), None, "{bad:?}");
        }
    }

    #[test]
    fn fixture_profile_must_be_a_scenario_folder_directly_below_the_smoke_folder() {
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let smoke = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tools")
            .join("temp")
            .join(format!("fixture-smoke-{}", new_id()));
        let _remove = Remove(smoke.clone());
        let cef = smoke.join("c2-read-unit");
        let webview2 = smoke.join("v06-read-unit");
        let nested = smoke.join("other").join("c2-read-unit");
        for folder in [&cef, &webview2, &nested] {
            std::fs::create_dir_all(folder.join("naru")).unwrap();
        }
        if !absolute_d_path(&smoke) {
            // The checks below hold only on the project's D drive.
            return;
        }
        let cef_arguments = |folder: &Path| {
            vec![
                OsString::from(format!("--profile={}", folder.display())),
                OsString::from("--naru-debug-port=9333"),
            ]
        };
        let check = |profile: &Path, scenario, arguments: &[OsString], port| {
            isolated_profile(profile, scenario, arguments, port, &smoke)
        };
        // CEF: the AI data folder is `naru` below the named profile.
        assert!(check(
            &cef.join("naru"),
            Scenario::Read,
            &cef_arguments(&cef),
            None
        ));
        assert!(!check(&cef, Scenario::Read, &cef_arguments(&cef), None));
        assert!(!check(
            &cef.join("naru"),
            Scenario::Open,
            &cef_arguments(&cef),
            None
        ));
        assert!(!check(
            &nested.join("naru"),
            Scenario::Read,
            &cef_arguments(&nested),
            None
        ));
        // A WebView2-named folder is not a CEF fixture profile and vice versa.
        assert!(!check(
            &webview2.join("naru"),
            Scenario::Read,
            &cef_arguments(&webview2),
            None
        ));
        let pair = |folder: &Path| vec![OsString::from("--profile"), folder.into()];
        assert!(check(
            &webview2,
            Scenario::Read,
            &pair(&webview2),
            Some("5000")
        ));
        assert!(!check(&webview2, Scenario::Read, &pair(&webview2), None));
        assert!(!check(&cef, Scenario::Read, &pair(&cef), Some("5000")));
        assert!(!check(
            &webview2.join("naru"),
            Scenario::Read,
            &pair(&webview2),
            Some("5000")
        ));
    }

    #[test]
    fn fragment_same_url_and_second_origin_accept_only_their_fixed_routes() {
        let base = parse_origin("http://127.0.0.1:8000").unwrap();
        let mut fixture = Fixture {
            scenario: Scenario::NavigateFragment,
            origin: base,
            redirect_origin: None,
        };
        assert_eq!(
            fixture.destination().as_str(),
            "http://127.0.0.1:8000/fixture/start#agent-fragment"
        );
        assert!(fixture.accepts_url(fixture.destination().as_str()));
        assert!(!fixture.accepts_url("http://127.0.0.1:8000/fixture/start#other"));
        fixture.scenario = Scenario::NavigateSameUrl;
        assert_eq!(
            fixture.destination().as_str(),
            "http://127.0.0.1:8000/fixture/start"
        );
        assert!(!fixture.accepts_url("http://127.0.0.1:8000/fixture/start#agent-fragment"));
        fixture.scenario = Scenario::Navigate;
        fixture.redirect_origin = Some(parse_origin("http://127.0.0.1:8001").unwrap());
        assert!(fixture.accepts_url("http://127.0.0.1:8001/fixture/navigate-final"));
        assert!(!fixture.accepts_url("http://127.0.0.1:8001/fixture/other"));
        assert!(!fixture.accepts_url("http://127.0.0.1:8002/fixture/navigate-final"));
        assert!(!fixture.accepts_url("http://127.0.0.1:8000/auth/callback"));
    }

    #[test]
    fn fixture_open_uses_common_loop_and_correlated_results_to_inspect_the_created_tab() {
        verify_fixture_open(true);
        verify_fixture_open(false);
    }

    fn verify_fixture_open(has_initial_tab: bool) {
        let fixture = Fixture {
            scenario: Scenario::Open,
            origin: parse_origin("http://127.0.0.1:8000").unwrap(),
            redirect_origin: None,
        };
        let initial = TabInfo {
            tab_ref: new_opaque_ref(RefKind::Tab),
            title: "fixture".into(),
            url: fixture.url("/fixture/start").into(),
            document_ref: Some(new_opaque_ref(RefKind::Document)),
            loading: false,
            active: true,
        };
        let created = TabLocation {
            tab_ref: new_opaque_ref(RefKind::Tab),
            document_ref: new_opaque_ref(RefKind::Document),
            url: fixture.url("/fixture/open-final").into(),
        };
        let request = AgentRequest {
            request_id: 1,
            conversation_id: new_id(),
            user_message_id: new_id(),
            assistant_message_id: new_id(),
            provider: AgentProvider::OpenAiCodex,
            model: MODEL_ID.into(),
            prompt: "This prompt is fixture data only".into(),
            instructions: None,
            history: vec![],
            scope: BrowserScope {
                tab_ids: if has_initial_tab { vec![1] } else { vec![] },
            },
        };
        let run = RunKey::new(1);
        let mut model = fixture.model();
        let mut calls = Vec::new();
        let mut opened = false;
        let answer = run_openai_agent(
            &request,
            &run,
            AgentMode::Navigate.tool_names(),
            &RunTiming::new(Instant::now()),
            |body| model.step(&body),
            |request| {
                assert_eq!(request.run, run);
                calls.push(request.call.name());
                let (data, effect) = match &request.call {
                    BrowserCall::ListTabs(_) => {
                        let mut tabs = Vec::new();
                        if has_initial_tab {
                            tabs.push(initial.clone());
                        }
                        if opened {
                            tabs.push(TabInfo {
                                tab_ref: created.tab_ref.clone(),
                                title: "opened".into(),
                                url: created.url.clone(),
                                document_ref: Some(created.document_ref.clone()),
                                loading: false,
                                active: false,
                            });
                        }
                        (
                            BrowserResult::ListTabs(ListTabsResult { tabs }),
                            Effect::None,
                        )
                    }
                    BrowserCall::OpenTab(args) => {
                        assert_eq!(args.url, "http://127.0.0.1:8000/fixture/open");
                        opened = true;
                        (BrowserResult::TabLocation(created.clone()), Effect::Applied)
                    }
                    BrowserCall::InspectTab(args) => {
                        assert_eq!(args.tab_ref, created.tab_ref);
                        (
                            BrowserResult::InspectTab(InspectResult {
                                tab_ref: created.tab_ref.clone(),
                                document_ref: created.document_ref.clone(),
                                snapshot_ref: new_opaque_ref(RefKind::Snapshot),
                                url: created.url.clone(),
                                title: "opened".into(),
                                scope: FrameScope::MainFrame,
                                nodes: vec![],
                                truncated: false,
                                omitted_frames: 0,
                            }),
                            Effect::None,
                        )
                    }
                    _ => panic!("unexpected tool"),
                };
                Ok(ToolResult::ok(&request, effect, data))
            },
            || false,
        )
        .unwrap();
        assert_eq!(calls, ["list_tabs", "open_tab", "list_tabs", "inspect_tab"]);
        assert_eq!(answer, "승인한 탭 작업 결과를 확인했습니다.");
    }

    const ACT_SCENARIOS: [&str; 12] = [
        "click_button",
        "click_link",
        "click_blocked",
        "click_popup_blocked",
        "click_obscured",
        "click_stale",
        "fill",
        "fill_clear",
        "fill_sensitive",
        "scroll",
        "deny_click",
        "click_twice",
    ];

    #[test]
    fn page_action_scenarios_run_in_act_mode_on_their_own_pages() {
        let mut pages = Vec::new();
        for name in ACT_SCENARIOS {
            let scenario: Scenario = name.parse().unwrap();
            assert_eq!(scenario.name(), name);
            assert_eq!(scenario.mode(), AgentMode::Act, "{name}");
            let plan = scenario.act().unwrap();
            assert_eq!(scenario.route(), plan.page);
            assert_eq!(
                plan.page,
                format!("/fixture/act/{}", name.replace('_', "-")),
                "{name}"
            );
            assert!(valid_profile_name(
                Path::new(&format!("c2-{name}-1")),
                scenario,
                "c2"
            ));
            pages.push(plan.page);
        }
        pages.dedup();
        assert_eq!(pages.len(), ACT_SCENARIOS.len());
        for other in ["read", "open", "navigate", "deny", "expire"] {
            let scenario: Scenario = other.parse().unwrap();
            assert!(scenario.act().is_none());
            assert_ne!(scenario.mode(), AgentMode::Act);
        }
        // An act fixture refuses a run in another mode.
        let fixture = Fixture::for_test("fill", "http://127.0.0.1:8000").unwrap();
        let request = act_request();
        assert!(fixture.validate(&request, AgentMode::Act).is_ok());
        assert!(fixture.validate(&request, AgentMode::Navigate).is_err());
    }

    fn act_request() -> AgentRequest {
        AgentRequest {
            request_id: 1,
            conversation_id: new_id(),
            user_message_id: new_id(),
            assistant_message_id: new_id(),
            provider: AgentProvider::OpenAiCodex,
            model: MODEL_ID.into(),
            prompt: "This prompt is fixture data only".into(),
            instructions: None,
            history: vec![],
            scope: BrowserScope { tab_ids: vec![1] },
        }
    }

    /// Plays the browser for one page-action scenario: the page of the plan
    /// with a few nodes, and `outcome` (given the page and the page a link
    /// leads to) as the answer to the action call.
    /// Returns the calls the fixture made and how its run ended.
    fn play_act(
        name: &str,
        nodes: &[(&str, &str, bool)],
        outcome: impl Fn(&ToolRequest, &TabLocation, &TabLocation) -> ToolResult,
    ) -> (Vec<String>, Result<String, String>) {
        let fixture = Fixture::for_test(name, "http://127.0.0.1:8000").unwrap();
        let plan = fixture.scenario.act().unwrap();
        let page = TabLocation {
            tab_ref: new_opaque_ref(RefKind::Tab),
            document_ref: new_opaque_ref(RefKind::Document),
            url: fixture.url(plan.page).into(),
        };
        let next = TabLocation {
            tab_ref: page.tab_ref.clone(),
            document_ref: new_opaque_ref(RefKind::Document),
            url: fixture.url("/fixture/act/next").into(),
        };
        let snapshot_ref = new_opaque_ref(RefKind::Snapshot);
        let node_refs: Vec<String> = nodes
            .iter()
            .map(|_| new_opaque_ref(RefKind::Node))
            .collect();
        let request = act_request();
        let run = RunKey::new(1);
        let mut model = fixture.model();
        let mut calls = Vec::new();
        let mut moved = false;
        let answer = run_openai_agent(
            &request,
            &run,
            AgentMode::Act.tool_names(),
            &RunTiming::new(Instant::now()),
            |body| model.step(&body),
            |request| {
                calls.push(match &request.call {
                    BrowserCall::Click(args) => {
                        assert_eq!(args.snapshot_ref, snapshot_ref);
                        let index = node_refs.iter().position(|node| *node == args.node_ref);
                        format!("click {}", nodes[index.unwrap()].1)
                    }
                    BrowserCall::Fill(args) => {
                        assert_eq!(args.snapshot_ref, snapshot_ref);
                        let index = node_refs.iter().position(|node| *node == args.node_ref);
                        format!("fill {} [{}]", nodes[index.unwrap()].1, args.text)
                    }
                    BrowserCall::Scroll(args) => {
                        assert_eq!(args.snapshot_ref, snapshot_ref);
                        assert_eq!(args.direction, Direction::Down);
                        format!("scroll {}", args.pixels)
                    }
                    other => other.name().to_owned(),
                });
                let shown = if moved { &next } else { &page };
                Ok(match &request.call {
                    BrowserCall::ListTabs(_) => ToolResult::ok(
                        &request,
                        Effect::None,
                        BrowserResult::ListTabs(ListTabsResult {
                            tabs: vec![TabInfo {
                                tab_ref: shown.tab_ref.clone(),
                                title: "fixture".into(),
                                url: shown.url.clone(),
                                document_ref: Some(shown.document_ref.clone()),
                                loading: false,
                                active: true,
                            }],
                        }),
                    ),
                    BrowserCall::InspectTab(_) => ToolResult::ok(
                        &request,
                        Effect::None,
                        BrowserResult::InspectTab(InspectResult {
                            tab_ref: shown.tab_ref.clone(),
                            document_ref: shown.document_ref.clone(),
                            snapshot_ref: snapshot_ref.clone(),
                            url: shown.url.clone(),
                            title: "fixture".into(),
                            scope: FrameScope::MainFrame,
                            nodes: nodes
                                .iter()
                                .zip(&node_refs)
                                .map(|((role, name, editable), node_ref)| NodeInfo {
                                    node_ref: node_ref.clone(),
                                    role: (*role).into(),
                                    name: (*name).into(),
                                    disabled: false,
                                    editable: *editable,
                                })
                                .collect(),
                            truncated: false,
                            omitted_frames: 0,
                        }),
                    ),
                    _ => {
                        let result = outcome(&request, &page, &next);
                        moved = matches!(&result.data,
                            Some(BrowserResult::Click(click)) if click.document_changed);
                        result
                    }
                })
            },
            || false,
        );
        (calls, answer)
    }

    /// A click that left the tab at `at`; `moved` says whether that is a new document.
    fn clicked(request: &ToolRequest, at: &TabLocation, moved: bool) -> ToolResult {
        ToolResult::ok(
            request,
            Effect::Applied,
            BrowserResult::Click(ClickResult {
                clicked: true,
                tab_ref: at.tab_ref.clone(),
                document_ref: Some(at.document_ref.clone()),
                url: Some(at.url.clone()),
                document_changed: moved,
                url_changed: moved,
            }),
        )
    }

    const NODES: [(&str, &str, bool); 9] = [
        ("button", "기록", false),
        ("link", "다음 페이지", false),
        ("link", "콜백", false),
        ("link", "새 창 콜백", false),
        ("button", "가려진 버튼", false),
        ("button", "바뀌는 버튼", false),
        ("searchbox", "검색어", true),
        ("textbox", "", false),
        ("StaticText", "기록", false),
    ];

    #[test]
    fn page_action_fixtures_pick_their_node_by_name_and_check_the_result() {
        let error = |status, code, effect| {
            move |request: &ToolRequest, _: &TabLocation, _: &TabLocation| {
                ToolResult::failed(request, status, effect, ToolError::new(code))
            }
        };
        let blocked = error(ToolStatus::Error, ErrorCode::EngineError, Effect::Applied);
        let stale = error(ToolStatus::Error, ErrorCode::StaleTarget, Effect::None);
        let read = ["list_tabs", "inspect_tab"];
        type Played = (Vec<String>, Result<String, String>);
        let expect = |name: &str, call: &str, answer: &str, played: Played| {
            assert_eq!(played.0[..2], read, "{name}");
            assert_eq!(played.0[2], call, "{name}");
            assert_eq!(played.1.as_deref(), Ok(answer), "{name}");
            played.0.len()
        };

        // The button, not the text of the same name; the page stays.
        expect(
            "click_button",
            "click 기록",
            ACT_DONE,
            play_act("click_button", &NODES, |request, page, _| {
                clicked(request, page, false)
            }),
        );
        let count = expect(
            "click_link",
            "click 다음 페이지",
            ACT_DONE,
            play_act("click_link", &NODES, |request, _, next| {
                clicked(request, next, true)
            }),
        );
        // The new document is inspected before the answer.
        assert_eq!(count, 4);
        expect(
            "click_blocked",
            "click 콜백",
            ACT_REFUSED,
            play_act("click_blocked", &NODES, blocked),
        );
        expect(
            "click_popup_blocked",
            "click 새 창 콜백",
            ACT_REFUSED,
            play_act("click_popup_blocked", &NODES, blocked),
        );
        expect(
            "click_obscured",
            "click 가려진 버튼",
            ACT_REFUSED,
            play_act("click_obscured", &NODES, stale),
        );
        expect(
            "click_stale",
            "click 바뀌는 버튼",
            ACT_REFUSED,
            play_act("click_stale", &NODES, stale),
        );
        let filled = |filled| {
            move |request: &ToolRequest, _: &TabLocation, _: &TabLocation| {
                ToolResult::ok(
                    request,
                    Effect::Applied,
                    BrowserResult::Fill(FillResult { filled }),
                )
            }
        };
        expect(
            "fill",
            "fill 검색어 [naru 입력 시험]",
            ACT_DONE,
            play_act("fill", &NODES, filled(true)),
        );
        expect(
            "fill_clear",
            "fill 검색어 []",
            ACT_DONE,
            play_act("fill_clear", &NODES, filled(true)),
        );
        // The nameless field that cannot be edited is the password field.
        expect(
            "fill_sensitive",
            "fill  [naru-fixture]",
            ACT_REFUSED,
            play_act(
                "fill_sensitive",
                &NODES,
                error(ToolStatus::Error, ErrorCode::SensitiveField, Effect::None),
            ),
        );
        expect(
            "scroll",
            "scroll 600",
            ACT_DONE,
            play_act("scroll", &NODES, |request, _, _| {
                ToolResult::ok(
                    request,
                    Effect::Applied,
                    BrowserResult::Scroll(ScrollResult { scrolled: true }),
                )
            }),
        );
        expect(
            "deny_click",
            "click 기록",
            ACT_DENIED,
            play_act(
                "deny_click",
                &NODES,
                error(ToolStatus::Denied, ErrorCode::UserDenied, Effect::None),
            ),
        );

        // Two clicks of the same button with a new inspection in between.
        let (calls, answer) = play_act("click_twice", &NODES, |request, page, _| {
            clicked(request, page, false)
        });
        assert_eq!(
            calls,
            [
                "list_tabs",
                "inspect_tab",
                "click 기록",
                "inspect_tab",
                "click 기록"
            ]
        );
        assert_eq!(answer.as_deref(), Ok(ACT_DONE));
        // A first click that is denied or moves the page ends the run.
        for outcome in [
            play_act(
                "click_twice",
                &NODES,
                error(ToolStatus::Denied, ErrorCode::UserDenied, Effect::None),
            ),
            play_act("click_twice", &NODES, |request, _, next| {
                clicked(request, next, true)
            }),
        ] {
            assert_eq!(outcome.0.len(), 3);
            assert_eq!(outcome.1, Err(RESULT_ERROR.into()));
        }

        // Any other result fails the run instead of being talked around.
        for (name, played) in [
            ("fill", play_act("fill", &NODES, filled(false))),
            ("click_blocked", play_act("click_blocked", &NODES, stale)),
            (
                "click_obscured",
                play_act("click_obscured", &NODES, blocked),
            ),
            (
                "click_link",
                play_act("click_link", &NODES, |request, page, _| {
                    clicked(request, page, false)
                }),
            ),
            (
                "click_button",
                play_act("click_button", &NODES, |request, _, next| {
                    clicked(request, next, true)
                }),
            ),
            (
                "deny_click",
                play_act("deny_click", &NODES, |request, page, _| {
                    clicked(request, page, false)
                }),
            ),
            (
                "scroll",
                play_act("scroll", &NODES, |request, _, _| {
                    ToolResult::ok(
                        request,
                        Effect::Applied,
                        BrowserResult::Scroll(ScrollResult { scrolled: false }),
                    )
                }),
            ),
        ] {
            assert_eq!(played.1, Err(RESULT_ERROR.into()), "{name}");
        }
        // A page without the node, or with two of them, is not acted on.
        let (calls, answer) = play_act("click_button", &NODES[1..8], stale);
        assert_eq!((calls.len(), answer), (2, Err(RESULT_ERROR.into())));
        let twice = [NODES[0], NODES[0]];
        let (calls, answer) = play_act("deny_click", &twice, stale);
        assert_eq!((calls.len(), answer), (2, Err(RESULT_ERROR.into())));
    }
}
