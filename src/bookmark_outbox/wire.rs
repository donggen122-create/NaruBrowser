use serde::{Deserialize, Deserializer};
use serde_json::Value;
use uuid::Uuid;

use super::{Action, Scope, INVALID};
use crate::device_service::copy_wire::{
    self, valid_name, MAX_BOOKMARK_TITLE_UNITS, MAX_GROUP_NAME_UNITS,
};

pub(super) use copy_wire::{MAX_VALUE_BYTES, SHORTCUTS_ID};
const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub(super) const SHORTCUTS_TITLE: &str = "새 탭 바로가기";

#[derive(Deserialize)]
pub(super) enum RequestType {
    #[serde(rename = "naru_bookmark_outbox")]
    BookmarkOutbox,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Input {
    List {
        #[serde(rename = "type")]
        _kind: RequestType,
    },
    Enqueue {
        #[serde(rename = "type")]
        _kind: RequestType,
        job_id: String,
        endpoint: String,
        account_id: String,
        object_id: String,
        token: String,
        action: Action,
        #[serde(default)]
        scope: Scope,
        expected_version: u64,
        #[serde(default, deserialize_with = "present")]
        value: Option<Value>,
    },
    Retry {
        #[serde(rename = "type")]
        _kind: RequestType,
        job_id: String,
    },
    Remove {
        #[serde(rename = "type")]
        _kind: RequestType,
        job_id: String,
    },
}

impl Input {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(INVALID.into());
        }
        serde_json::from_slice(bytes).map_err(|_| INVALID.into())
    }
}

pub(super) fn present<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(de).map(Some)
}

pub(super) fn parse_job_id(id: &str) -> Result<String, String> {
    let canonical = Uuid::parse_str(id).map_err(|_| INVALID)?.to_string();
    if !canonical.eq_ignore_ascii_case(id) {
        return Err(INVALID.into());
    }
    Ok(canonical)
}

impl Scope {
    pub(super) fn valid_object_id(self, id: &str) -> bool {
        match self {
            // Earlier bookmark requests could use any valid object ID.
            Self::Bookmark => true,
            Self::TabGroup => copy_wire::valid_group_object_id(id),
            Self::Shortcuts => id == SHORTCUTS_ID,
        }
    }

    pub(super) fn title(self, value: &Value) -> Option<&str> {
        match self {
            Self::Bookmark => value["title"].as_str(),
            Self::TabGroup => value["name"].as_str(),
            Self::Shortcuts => Some(SHORTCUTS_TITLE),
        }
    }

    pub(super) fn valid_title(self, title: &str) -> bool {
        match self {
            Self::Bookmark => valid_name(title, MAX_BOOKMARK_TITLE_UNITS),
            Self::TabGroup => valid_name(title, MAX_GROUP_NAME_UNITS),
            Self::Shortcuts => title == SHORTCUTS_TITLE,
        }
    }

    pub(super) fn valid_value(self, value: &Value) -> bool {
        match self {
            Self::Bookmark => copy_wire::bookmark(value).is_some(),
            Self::TabGroup => copy_wire::group_name(value).is_some(),
            Self::Shortcuts => copy_wire::valid_shortcuts_value(value, true),
        }
    }

    pub(super) fn valid_remote_value(self, value: &Value) -> bool {
        match self {
            // Older shortcut clients could write a safe URL before normalization.
            Self::Shortcuts => copy_wire::valid_shortcuts_value(value, false),
            Self::Bookmark | Self::TabGroup => self.valid_value(value),
        }
    }
}
