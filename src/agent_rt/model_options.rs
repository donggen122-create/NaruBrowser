//! The options of the model of a session: how hard it thinks and whether
//! it runs on the faster tier (docs/CEF_R9_SESSIONS.md, 4).
//!
//! Both are chosen by the user, per session, with an account default.
//! "Not chosen" is a state of its own and means exactly the request the
//! application sent before these options existed: nothing about reasoning
//! and nothing about the service tier.
//!
//! What a model supports comes from the model list of the backend when it
//! says so (`Declared`); for the rest from one small table, and for a model
//! nothing is known about the answer is the conservative one: `low`,
//! `medium`, `high`, and no fast mode.

use serde::{Deserialize, Deserializer, Serialize};

/// How hard the model thinks, from the least to the most. The order is the
/// order of the derive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// A level by its name; the backend calls `off` `none`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "none" => Some(Self::Off),
            other => Self::ALL.into_iter().find(|level| level.as_str() == other),
        }
    }

    /// The value of `reasoning.effort` of a Responses request. Every level
    /// but `off` goes under its own name: the model list of the service
    /// names `max` as an effort of its own (seen 2026-11-19).
    pub fn api_effort(self) -> &'static str {
        match self {
            Self::Off => "none",
            other => other.as_str(),
        }
    }
}

/// What the model list of the backend says about a model; each part is
/// `None` when it does not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declared {
    pub levels: Option<Vec<ThinkingLevel>>,
    pub default_level: Option<ThinkingLevel>,
    pub fast: Option<bool>,
}

impl Declared {
    /// The declared values as the model list stores them (names, as the
    /// backend writes them). Names that are not a level are left out.
    pub fn from_names(
        levels: Option<&[String]>,
        default_level: Option<&str>,
        fast: Option<bool>,
    ) -> Self {
        Self {
            levels: levels.map(|names| {
                names
                    .iter()
                    .filter_map(|name| ThinkingLevel::parse(name))
                    .collect()
            }),
            default_level: default_level.and_then(ThinkingLevel::parse),
            fast,
        }
    }

    /// The backend said something about the model.
    pub fn is_empty(&self) -> bool {
        self.levels.is_none() && self.default_level.is_none() && self.fast.is_none()
    }
}

/// What a model supports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCaps {
    /// In order, from the least to the most; never empty.
    pub levels: Vec<ThinkingLevel>,
    /// What "not chosen" amounts to, when it is known.
    pub default_level: Option<ThinkingLevel>,
    pub fast: bool,
}

/// What is known about no model: the levels every model of the family has
/// and no fast tier.
const UNKNOWN_LEVELS: [ThinkingLevel; 3] = [
    ThinkingLevel::Low,
    ThinkingLevel::Medium,
    ThinkingLevel::High,
];

/// The table for the models the backend does not describe. Fast mode is in
/// none of its lines: it is offered only where the backend says so.
fn known(model_id: &str) -> Option<&'static [ThinkingLevel]> {
    const WITH_XHIGH: [ThinkingLevel; 4] = [
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Xhigh,
    ];
    match model_id {
        "gpt-5.4" | "gpt-5.5" => Some(&WITH_XHIGH),
        _ => None,
    }
}

/// What a model supports: the backend's own data where it has it, the table
/// where it has not.
pub fn capabilities(model_id: &str, declared: Option<&Declared>) -> ModelCaps {
    let mut levels: Vec<ThinkingLevel> = declared
        .and_then(|declared| declared.levels.clone())
        .unwrap_or_default();
    levels.sort();
    levels.dedup();
    if levels.is_empty() {
        levels = known(model_id).unwrap_or(&UNKNOWN_LEVELS).to_vec();
    }
    let default_level = declared
        .and_then(|declared| declared.default_level)
        .filter(|level| levels.contains(level));
    ModelCaps {
        default_level,
        fast: declared.and_then(|declared| declared.fast).unwrap_or(false),
        levels,
    }
}

/// A level the model supports: the one asked for, else the next supported
/// one below it, else (none is below) the lowest supported one.
pub fn clamp(level: ThinkingLevel, supported: &[ThinkingLevel]) -> ThinkingLevel {
    if supported.contains(&level) {
        return level;
    }
    supported
        .iter()
        .copied()
        .filter(|known| *known < level)
        .max()
        .or_else(|| supported.iter().copied().min())
        .unwrap_or(level)
}

/// The level that is sent: the one asked for when the model lists it, else
/// the clamped one. `max` is sent only to a model that lists it.
pub fn request_level(level: ThinkingLevel, supported: &[ThinkingLevel]) -> ThinkingLevel {
    clamp(level, supported)
}

/// What a model call is given of the options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    /// `None`: no `reasoning` is sent.
    pub effort: Option<ThinkingLevel>,
    /// `service_tier: "priority"` is sent.
    pub fast: bool,
}

/// The options a call is given for what the session chose and what the
/// model supports. A choice that was not made sends nothing; fast mode on
/// a model that does not have it is off.
pub fn resolve(chosen: Option<ThinkingLevel>, fast: Option<bool>, caps: &ModelCaps) -> Resolved {
    Resolved {
        effort: chosen.map(|level| request_level(level, &caps.levels)),
        fast: fast == Some(true) && caps.fast,
    }
}

/// What the session shows as its level: the chosen one as it is sent, else
/// what "not chosen" amounts to for the model.
pub fn effective_level(chosen: Option<ThinkingLevel>, caps: &ModelCaps) -> Option<ThinkingLevel> {
    match chosen {
        Some(level) => Some(request_level(level, &caps.levels)),
        None => caps.default_level,
    }
}

/// A command field that is absent (`None`: leave it), `null` (`Some(None)`:
/// not chosen) or a value (`Some(Some(..))`).
pub fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A change of the options of a session; what is `None` stays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptionsPatch {
    pub thinking_level: Option<Option<ThinkingLevel>>,
    pub fast_mode: Option<Option<bool>>,
}

impl OptionsPatch {
    pub fn is_empty(&self) -> bool {
        self.thinking_level.is_none() && self.fast_mode.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use ThinkingLevel::*;

    fn caps(levels: &[ThinkingLevel], fast: bool) -> ModelCaps {
        ModelCaps {
            levels: levels.to_vec(),
            default_level: None,
            fast,
        }
    }

    #[test]
    fn levels_are_named_in_order_and_the_backend_calls_off_none() {
        assert_eq!(
            ThinkingLevel::ALL.map(ThinkingLevel::as_str),
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert!(ThinkingLevel::ALL.windows(2).all(|pair| pair[0] < pair[1]));
        for level in ThinkingLevel::ALL {
            assert_eq!(ThinkingLevel::parse(level.as_str()), Some(level));
            assert_eq!(serde_json::to_value(level).unwrap(), json!(level.as_str()));
        }
        assert_eq!(ThinkingLevel::parse("none"), Some(Off));
        assert_eq!(ThinkingLevel::parse("extreme"), None);
        assert!(serde_json::from_value::<ThinkingLevel>(json!("Extra High")).is_err());
    }

    #[test]
    fn each_level_maps_to_the_value_of_the_api() {
        let sent: Vec<&str> = ThinkingLevel::ALL.map(ThinkingLevel::api_effort).to_vec();
        assert_eq!(
            sent,
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn a_level_a_model_does_not_support_goes_down_and_the_lowest_is_the_floor() {
        let three = [Low, Medium, High];
        assert_eq!(clamp(Medium, &three), Medium);
        assert_eq!(clamp(Xhigh, &three), High);
        assert_eq!(clamp(Max, &three), High);
        // Between two supported levels: the one below.
        assert_eq!(clamp(Minimal, &[Off, Medium, High]), Off);
        assert_eq!(clamp(Low, &[Off, Medium, High]), Off);
        // Nothing below: the lowest supported.
        assert_eq!(clamp(Off, &three), Low);
        assert_eq!(clamp(Minimal, &three), Low);
        assert_eq!(clamp(Off, &[Medium, High, Xhigh]), Medium);
        // A list with `max`: `max` is itself and is sent as itself.
        let with_max = [Low, High, Max];
        assert_eq!(clamp(Max, &with_max), Max);
        assert_eq!(request_level(Max, &with_max), Max);
        assert_eq!(request_level(Max, &[Max]), Max);
        assert_eq!(request_level(Xhigh, &with_max), High);
        assert_eq!(request_level(Xhigh, &[Low, Medium, High, Xhigh]), Xhigh);
        assert_eq!(request_level(Max, &[Low, Medium, High, Xhigh]), Xhigh);
        assert_eq!(request_level(Max, &three), High);
    }

    #[test]
    fn what_a_model_supports_is_the_backends_word_then_the_table_then_the_cautious_default() {
        // Nothing known.
        let unknown = capabilities("some-model", None);
        assert_eq!(unknown.levels, [Low, Medium, High]);
        assert_eq!(unknown.default_level, None);
        assert!(!unknown.fast);
        // The table.
        assert_eq!(
            capabilities("gpt-5.5", None).levels,
            [Low, Medium, High, Xhigh]
        );
        assert!(!capabilities("gpt-5.5", None).fast);
        // The backend says: its levels win (sorted, once each), its default
        // counts when it is one of them, fast mode is offered where it says.
        let declared = Declared::from_names(
            Some(&[
                "high".into(),
                "none".into(),
                "low".into(),
                "high".into(),
                "?".into(),
            ]),
            Some("low"),
            Some(true),
        );
        let caps = capabilities("gpt-5.5", Some(&declared));
        assert_eq!(caps.levels, [Off, Low, High]);
        assert_eq!(caps.default_level, Some(Low));
        assert!(caps.fast);
        // A default that is not among the levels is not kept.
        let odd = Declared::from_names(Some(&["low".into()]), Some("xhigh"), None);
        assert_eq!(capabilities("m", Some(&odd)).default_level, None);
        // A backend that names no level leaves the table.
        let silent = Declared::from_names(Some(&[]), Some("medium"), Some(false));
        let caps = capabilities("gpt-5.4", Some(&silent));
        assert_eq!(caps.levels, [Low, Medium, High, Xhigh]);
        assert_eq!(caps.default_level, Some(Medium));
        assert!(!caps.fast);
        assert!(Declared::default().is_empty());
        assert!(!silent.is_empty());
    }

    #[test]
    fn a_call_is_given_only_what_was_chosen_and_the_model_has() {
        let plain = caps(&[Low, Medium, High], false);
        let fast = caps(&[Low, Medium, High, Xhigh], true);
        assert_eq!(resolve(None, None, &plain), Resolved::default());
        assert_eq!(resolve(None, Some(false), &fast), Resolved::default());
        assert_eq!(
            resolve(Some(Xhigh), Some(true), &plain),
            Resolved {
                effort: Some(High),
                fast: false
            }
        );
        assert_eq!(
            resolve(Some(Max), Some(true), &fast),
            Resolved {
                effort: Some(Xhigh),
                fast: true
            }
        );
        assert_eq!(
            resolve(None, Some(true), &fast),
            Resolved {
                effort: None,
                fast: true
            }
        );
        // What the session shows.
        let mut known = plain.clone();
        known.default_level = Some(Medium);
        assert_eq!(effective_level(None, &known), Some(Medium));
        assert_eq!(effective_level(None, &plain), None);
        assert_eq!(effective_level(Some(Off), &known), Some(Low));
        assert_eq!(effective_level(Some(Max), &known), Some(High));
    }

    #[test]
    fn the_model_list_carries_what_a_model_supports() {
        use crate::ai::AiModel;
        let named = |id: &str| AiModel {
            id: id.into(),
            name: id.into(),
            ..AiModel::default()
        };
        let plain = serde_json::to_value(named("x").with_options()).unwrap();
        assert_eq!(plain["thinking_levels"], json!(["low", "medium", "high"]));
        assert_eq!(plain["default_thinking_level"], serde_json::Value::Null);
        assert_eq!(plain["supports_fast_mode"], false);
        let backend = AiModel {
            reasoning_levels: Some(vec!["low".into(), "medium".into(), "xhigh".into()]),
            default_reasoning_level: Some("medium".into()),
            fast_tier: Some(true),
            ..named("y")
        }
        .with_options();
        let backend = serde_json::to_value(backend).unwrap();
        assert_eq!(
            backend["thinking_levels"],
            json!(["low", "medium", "xhigh"])
        );
        assert_eq!(backend["default_thinking_level"], "medium");
        assert_eq!(backend["supports_fast_mode"], true);
        // A list stored before these fields existed is read as it was.
        let old: AiModel = serde_json::from_value(json!({"id": "z", "name": "Z"})).unwrap();
        assert!(old.declared().is_empty());
    }

    #[test]
    fn a_command_field_tells_absent_from_null() {
        #[derive(Deserialize)]
        struct Probe {
            #[serde(default, deserialize_with = "present")]
            level: Option<Option<ThinkingLevel>>,
        }
        let read = |value: serde_json::Value| serde_json::from_value::<Probe>(value).unwrap();
        assert_eq!(read(json!({})).level, None);
        assert_eq!(read(json!({"level": null})).level, Some(None));
        assert_eq!(read(json!({"level": "high"})).level, Some(Some(High)));
        assert!(serde_json::from_value::<Probe>(json!({"level": "ultra"})).is_err());
    }
}
