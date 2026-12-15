use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{bounded_value, copy_wire, fields, present, valid_id};

// The server also stops a page when the serialized rows would exceed 256 KiB.
pub(super) const PAGE_LIMIT: usize = 32;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    next_cursor: u64,
    has_more: bool,
    objects: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    id: String,
    version: u64,
    cursor: u64,
    deleted: bool,
    #[serde(default, deserialize_with = "present")]
    value: Option<Value>,
}

pub(super) fn after(body: &Value) -> Option<u64> {
    if !fields(body, &["after"]) {
        return None;
    }
    body["after"]
        .as_u64()
        .filter(|after| *after <= MAX_SAFE_INTEGER)
}

pub(super) fn project(status: u16, after: u64, body: &[u8]) -> Option<Value> {
    if status != 200 {
        if status == 400 {
            let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            if value["error"] == "cursor_ahead" {
                if let Some(current_cursor) = value["current_cursor"]
                    .as_u64()
                    .filter(|cursor| *cursor <= MAX_SAFE_INTEGER && *cursor < after)
                {
                    return Some(
                        json!({ "error": "cursor_ahead", "current_cursor": current_cursor }),
                    );
                }
            }
        }
        return Some(Value::Null);
    }
    let page: Page = serde_json::from_slice(body).ok()?;
    if page.objects.len() > PAGE_LIMIT || (page.objects.is_empty() && page.has_more) {
        return None;
    }
    let mut latest = after;
    let mut seen = BTreeSet::new();
    let mut changes = Vec::with_capacity(page.objects.len());
    for object in &page.objects {
        if !valid_id(&object.id)
            || !seen.insert(object.id.as_str())
            || object.version == 0
            || object.version > object.cursor
            || object.cursor <= latest
            || object.cursor > MAX_SAFE_INTEGER
        {
            return None;
        }
        let (kind, title) = match (object.deleted, object.value.as_ref()) {
            (true, None) => ("deleted", None),
            (false, Some(value)) if bounded_value(value) => {
                let copy = copy_wire::bookmark(value).or_else(|| {
                    if !copy_wire::valid_group_object_id(&object.id) {
                        return None;
                    }
                    copy_wire::group_name(value).map(|name| ("group", name))
                });
                copy.map_or(("other", None), |(kind, title)| (kind, Some(title)))
            }
            _ => return None,
        };
        let mut change = json!({
            "id": object.id,
            "version": object.version,
            "cursor": object.cursor,
            "kind": kind,
        });
        if let Some(title) = title {
            change["title"] = json!(title);
        }
        changes.push(change);
        latest = object.cursor;
    }
    if page.next_cursor != latest {
        return None;
    }
    Some(json!({
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "changes": changes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(after: u64, next: u64, has_more: bool, objects: Vec<Value>) -> Option<Value> {
        let value = json!({"next_cursor": next, "has_more": has_more, "objects": objects});
        project(200, after, value.to_string().as_bytes())
    }

    fn live(id: &str, version: u64, cursor: u64, value: Value) -> Value {
        json!({"id": id, "version": version, "cursor": cursor, "deleted": false, "value": value})
    }

    #[test]
    fn projects_valid_copies_and_tombstones_without_values_or_urls() {
        let group = json!({
            "kind": "naru_saved_tab_group_v1", "name": "Group", "title": "Title",
            "color": "blue", "tabs": [{"url": "https://example.org/group-only"}],
        });
        let bookmark = json!({
            "kind": "naru_bookmark_v1", "title": "Bookmark", "url": "https://example.org/bookmark-only",
        });
        let folder = json!({
            "kind": "naru_bookmark_folder_v1", "title": "Folder", "children": [
                {"type": "bookmark", "title": "Child", "url": "https://example.org/folder-only"}
            ],
        });
        let result = page(
            10,
            22,
            true,
            vec![
                live("naru-tabgroup-legacy", 1, 11, bookmark.clone()),
                live("folder", 6, 15, folder),
                live("naru-tabgroup-good", 1, 18, group.clone()),
                json!({"id": "gone", "version": 3, "cursor": 22, "deleted": true}),
            ],
        );
        assert_eq!(
            result,
            Some(json!({"next_cursor": 22, "has_more": true, "changes": [
                {"id": "naru-tabgroup-legacy", "version": 1, "cursor": 11, "kind": "bookmark", "title": "Bookmark"},
                {"id": "folder", "version": 6, "cursor": 15, "kind": "folder", "title": "Folder"},
                {"id": "naru-tabgroup-good", "version": 1, "cursor": 18, "kind": "group", "title": "Group"},
                {"id": "gone", "version": 3, "cursor": 22, "kind": "deleted"},
            ]}))
        );

        let mut invalid = bookmark;
        invalid["url"] = json!("https://user:secret@example.org/");
        let result = page(
            22,
            26,
            false,
            vec![
                live("naru-tabgroup-Abc", 1, 23, group),
                live("invalid-bookmark", 1, 24, invalid),
                live("null", 1, 25, Value::Null),
                live("foreign", 1, 26, json!({"title": "Private"})),
            ],
        );
        assert_eq!(
            result,
            Some(json!({"next_cursor": 26, "has_more": false, "changes": [
                {"id": "naru-tabgroup-Abc", "version": 1, "cursor": 23, "kind": "other"},
                {"id": "invalid-bookmark", "version": 1, "cursor": 24, "kind": "other"},
                {"id": "null", "version": 1, "cursor": 25, "kind": "other"},
                {"id": "foreign", "version": 1, "cursor": 26, "kind": "other"},
            ]}))
        );
    }

    #[test]
    fn rejects_malformed_pages_and_scrubs_untrusted_error_bodies() {
        let row = live("row", 1, 11, Value::Null);
        let malformed = [
            live("../row", 1, 11, Value::Null),
            live("row", 0, 11, Value::Null),
            live("row", 12, 11, Value::Null),
            live("row", 1, 10, Value::Null),
            json!({"id": "row", "version": 1, "cursor": 11, "deleted": false}),
            json!({"id": "row", "version": 1, "cursor": 11, "deleted": true, "value": null}),
            json!({"id": "row", "version": 1, "cursor": 11, "deleted": true, "extra": "untrusted"}),
            live("large", 1, 11, json!("x".repeat(48 * 1024))),
        ];
        for object in malformed {
            assert!(page(10, 11, false, vec![object]).is_none());
        }
        assert!(page(10, 12, false, vec![row.clone()]).is_none());
        assert!(page(
            10,
            12,
            false,
            vec![row.clone(), live("row", 2, 12, Value::Null)]
        )
        .is_none());
        assert!(page(
            10,
            11,
            false,
            vec![row.clone(), live("other", 2, 11, Value::Null)]
        )
        .is_none());
        let full: Vec<_> = (1..=PAGE_LIMIT)
            .map(|n| live(&format!("row-{n}"), 1, 10 + n as u64, Value::Null))
            .collect();
        let last = 10 + PAGE_LIMIT as u64;
        assert!(page(10, last, true, full.clone()).is_some());
        let mut oversized = full;
        oversized.push(live("extra", 1, last + 1, Value::Null));
        assert!(page(10, last + 1, false, oversized).is_none());
        assert!(page(10, 11, false, vec![]).is_none());
        assert!(page(10, 10, true, vec![]).is_none());
        assert!(page(10, 10, false, vec![]).is_some());
        let too_large = MAX_SAFE_INTEGER + 1;
        assert!(page(
            10,
            too_large,
            false,
            vec![live("row", 1, too_large, Value::Null)]
        )
        .is_none());
        assert_eq!(
            after(&json!({"after": MAX_SAFE_INTEGER})),
            Some(MAX_SAFE_INTEGER)
        );
        assert!(project(
            200,
            10,
            br#"{"next_cursor":10,"has_more":false,"objects":[],"extra":1}"#
        )
        .is_none());
        assert_eq!(
            project(
                400,
                10,
                br#"{"error":"cursor_ahead","current_cursor":3,"untrusted":"secret"}"#
            ),
            Some(json!({"error":"cursor_ahead","current_cursor":3})),
        );
        assert_eq!(
            project(400, 10, br#"{"error":"cursor_ahead","current_cursor":10}"#),
            Some(Value::Null)
        );
        assert_eq!(
            project(404, 10, br#"{"error":"secret"}"#),
            Some(Value::Null)
        );
    }
}
