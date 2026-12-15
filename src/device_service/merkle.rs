//! Fail-closed prefix validators and response projectors for 16-way Merkle delta sync.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::valid_id;

/// Matches `server::state::merkle::MERKLE_DEPTH` (root "" -> depth 1 -> depth 2 -> depth 3 leaf buckets).
pub const MERKLE_DEPTH: usize = 3;
pub const MAX_MERKLE_CHILDREN: usize = 16;
pub const MAX_MERKLE_LEAVES: usize = 512;
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MerkleChildWire {
    prefix: String,
    hash_hex: String,
    item_count: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MerkleNodeWire {
    prefix: String,
    hash_hex: String,
    item_count: u64,
    children: Vec<MerkleChildWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MerkleLeafWire {
    id: String,
    version: u64,
    cursor: u64,
    deleted: bool,
    content_sha256: String,
}

fn is_lower_hex_byte(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn is_lower_hex(value: &str) -> bool {
    value.bytes().all(is_lower_hex_byte)
}

/// Internal Merkle node prefix for `merkle_node`: length `1..MERKLE_DEPTH`, lowercase ASCII hex only.
pub fn valid_node_prefix(prefix: &str) -> bool {
    (1..MERKLE_DEPTH).contains(&prefix.len()) && is_lower_hex(prefix)
}

/// Leaf bucket prefix for `merkle_leaves`: length `== MERKLE_DEPTH`, lowercase ASCII hex only.
pub fn valid_leaf_prefix(prefix: &str) -> bool {
    prefix.len() == MERKLE_DEPTH && is_lower_hex(prefix)
}

/// 64-character lowercase ASCII hex SHA-256 digest.
pub fn valid_hash(hex: &str) -> bool {
    hex.len() == 64 && is_lower_hex(hex)
}

/// Canonical mapping of an object id to a 64-char lowercase hex SHA-256 key
/// (matches `server::state::merkle::object_merkle_key`).
pub fn object_merkle_key(id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    format!("{:064x}", hasher.finalize())
}

/// Validates and projects a Merkle root or internal node response.
/// - Non-2xx status (e.g. 404, 401, 403, 500) -> `Some(Value::Null)` (allows 404 fallback).
/// - 2xx other than 200 (e.g. 204) -> `None` (fail-closed).
/// - 200 -> strict schema, prefix, hash, count, and child prefix validation.
pub fn project_node(status: u16, expected_prefix: &str, bytes: &[u8]) -> Option<Value> {
    if status != 200 {
        return (!(200..300).contains(&status)).then_some(Value::Null);
    }
    if !(expected_prefix.is_empty() || valid_node_prefix(expected_prefix)) {
        return None;
    }
    let node: MerkleNodeWire = serde_json::from_slice(bytes).ok()?;
    if node.prefix != expected_prefix
        || !valid_hash(&node.hash_hex)
        || node.item_count > MAX_SAFE_INT
        || node.children.len() > MAX_MERKLE_CHILDREN
    {
        return None;
    }

    let expected_child_len = expected_prefix.len() + 1;
    let mut seen_children = BTreeSet::new();
    let mut children = Vec::with_capacity(node.children.len());
    for child in &node.children {
        if child.prefix.len() != expected_child_len
            || !child.prefix.starts_with(expected_prefix)
            || !child
                .prefix
                .as_bytes()
                .last()
                .copied()
                .is_some_and(is_lower_hex_byte)
            || !seen_children.insert(child.prefix.as_str())
            || !valid_hash(&child.hash_hex)
            || child.item_count > MAX_SAFE_INT
        {
            return None;
        }
        children.push(json!({
            "prefix": child.prefix,
            "hash_hex": child.hash_hex,
            "item_count": child.item_count,
        }));
    }

    Some(json!({
        "prefix": node.prefix,
        "hash_hex": node.hash_hex,
        "item_count": node.item_count,
        "children": children,
    }))
}

/// Validates and projects a Merkle leaf bucket response (`Vec<MerkleLeafEntry>` JSON array)
/// into `{ "prefix": expected_prefix, "leaves": [...] }` metadata-only output.
/// - Non-2xx status -> `Some(Value::Null)`.
/// - 2xx other than 200 -> `None` (fail-closed).
/// - 200 -> strict array deserialization, bucket hash-prefix ownership, ID uniqueness,
///   safe integer bounds, and content hash validation.
pub fn project_leaves(status: u16, expected_prefix: &str, bytes: &[u8]) -> Option<Value> {
    if status != 200 {
        return (!(200..300).contains(&status)).then_some(Value::Null);
    }
    if !valid_leaf_prefix(expected_prefix) {
        return None;
    }
    let entries: Vec<MerkleLeafWire> = serde_json::from_slice(bytes).ok()?;
    if entries.len() > MAX_MERKLE_LEAVES {
        return None;
    }

    let mut seen_ids = BTreeSet::new();
    let mut leaves = Vec::with_capacity(entries.len());
    for entry in &entries {
        if !valid_id(&entry.id)
            || !seen_ids.insert(entry.id.as_str())
            || entry.version > MAX_SAFE_INT
            || entry.cursor > MAX_SAFE_INT
        {
            return None;
        }
        let valid_content_hash = if entry.deleted {
            entry.content_sha256.is_empty() || valid_hash(&entry.content_sha256)
        } else {
            valid_hash(&entry.content_sha256)
        };
        if !valid_content_hash {
            return None;
        }
        let key = object_merkle_key(&entry.id);
        if !key.starts_with(expected_prefix) {
            return None;
        }
        leaves.push(json!({
            "id": entry.id,
            "version": entry.version,
            "cursor": entry.cursor,
            "deleted": entry.deleted,
            "content_sha256": entry.content_sha256,
        }));
    }

    Some(json!({
        "prefix": expected_prefix,
        "leaves": leaves,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    fn leaf_prefix_for(id: &str) -> String {
        object_merkle_key(id)[..MERKLE_DEPTH].to_owned()
    }

    fn find_second_id_with_prefix(target_prefix: &str, exclude: &str) -> String {
        for n in 0..100_000u32 {
            let candidate = format!("obj-{n}");
            if candidate != exclude && leaf_prefix_for(&candidate) == target_prefix {
                return candidate;
            }
        }
        panic!("failed to find a second id for prefix {target_prefix}");
    }

    #[test]
    fn validates_node_leaf_prefixes_and_hashes() {
        assert!(valid_node_prefix("0"));
        assert!(valid_node_prefix("f"));
        assert!(valid_node_prefix("0a"));
        assert!(valid_node_prefix("ff"));

        for bad in ["", "000", "0000", "A", "0F", "../", "a/", "0\n", "0g", "a "] {
            assert!(!valid_node_prefix(bad), "expected reject for node prefix: {bad:?}");
        }

        assert!(valid_leaf_prefix("000"));
        assert!(valid_leaf_prefix("a9f"));
        assert!(valid_leaf_prefix("fff"));

        for bad in ["", "0", "00", "0000", "A00", "a0F", "../", "a/b", "00g", "00\0"] {
            assert!(!valid_leaf_prefix(bad), "expected reject for leaf prefix: {bad:?}");
        }

        assert!(valid_hash(&hash('a')));
        assert!(valid_hash(&hash('0')));
        assert!(!valid_hash(""));
        assert!(!valid_hash(&hash('A')));
        assert!(!valid_hash(&hash('g')));
        assert!(!valid_hash(&hash('a')[..63]));
        assert!(!valid_hash(&format!("{}a", hash('a'))));
    }

    #[test]
    fn projects_valid_merkle_nodes_and_rejects_malformed_responses() {
        let root_payload = json!({
            "prefix": "",
            "hash_hex": hash('a'),
            "item_count": 3,
            "children": [
                { "prefix": "0", "hash_hex": hash('0'), "item_count": 1 },
                { "prefix": "f", "hash_hex": hash('f'), "item_count": 2 }
            ]
        });
        assert_eq!(
            project_node(200, "", root_payload.to_string().as_bytes()),
            Some(root_payload.clone())
        );

        let depth2_payload = json!({
            "prefix": "a3",
            "hash_hex": hash('b'),
            "item_count": 1,
            "children": [
                { "prefix": "a3c", "hash_hex": hash('c'), "item_count": 1 }
            ]
        });
        assert_eq!(
            project_node(200, "a3", depth2_payload.to_string().as_bytes()),
            Some(depth2_payload)
        );

        // Non-2xx -> Some(Null) for 404 fallback / status propagation
        assert_eq!(project_node(404, "", br#"{"error":"not_found"}"#), Some(Value::Null));
        assert_eq!(project_node(401, "", br#"{"error":"unauthorized"}"#), Some(Value::Null));
        assert_eq!(project_node(500, "", br#"server error"#), Some(Value::Null));

        // 2xx other than 200 -> None (fail-closed)
        assert_eq!(project_node(204, "", b""), None);
        assert_eq!(project_node(201, "", root_payload.to_string().as_bytes()), None);

        // Invalid expected prefix
        assert_eq!(project_node(200, "abc", br#"{}"#), None);
        assert_eq!(project_node(200, "A", br#"{}"#), None);

        // Prefix mismatch
        assert_eq!(project_node(200, "a", root_payload.to_string().as_bytes()), None);

        // Unknown field rejected
        let unknown_field = json!({
            "prefix": "",
            "hash_hex": hash('a'),
            "item_count": 0,
            "children": [],
            "extra": "untrusted"
        });
        assert_eq!(project_node(200, "", unknown_field.to_string().as_bytes()), None);

        // Unknown child field rejected
        let unknown_child_field = json!({
            "prefix": "",
            "hash_hex": hash('a'),
            "item_count": 0,
            "children": [
                { "prefix": "0", "hash_hex": hash('0'), "item_count": 0, "url": "https://secret" }
            ]
        });
        assert_eq!(
            project_node(200, "", unknown_child_field.to_string().as_bytes()),
            None
        );

        // Invalid hash
        let bad_hash = json!({
            "prefix": "",
            "hash_hex": hash('A'),
            "item_count": 0,
            "children": []
        });
        assert_eq!(project_node(200, "", bad_hash.to_string().as_bytes()), None);

        // Safe integer overflow
        let overflow_count = json!({
            "prefix": "",
            "hash_hex": hash('a'),
            "item_count": MAX_SAFE_INT + 1,
            "children": []
        });
        assert_eq!(project_node(200, "", overflow_count.to_string().as_bytes()), None);

        // Duplicate child prefix
        let dup_child = json!({
            "prefix": "a",
            "hash_hex": hash('a'),
            "item_count": 2,
            "children": [
                { "prefix": "a0", "hash_hex": hash('0'), "item_count": 1 },
                { "prefix": "a0", "hash_hex": hash('1'), "item_count": 1 }
            ]
        });
        assert_eq!(project_node(200, "a", dup_child.to_string().as_bytes()), None);

        // Wrong child prefix (not starting with expected_prefix, wrong length, uppercase)
        for bad_child_prefix in ["b0", "a", "a00", "aA", "a/"] {
            let bad_child = json!({
                "prefix": "a",
                "hash_hex": hash('a'),
                "item_count": 1,
                "children": [
                    { "prefix": bad_child_prefix, "hash_hex": hash('0'), "item_count": 1 }
                ]
            });
            assert_eq!(
                project_node(200, "a", bad_child.to_string().as_bytes()),
                None,
                "expected reject for child prefix: {bad_child_prefix:?}"
            );
        }

        // More than 16 children rejected
        let mut too_many_children: Vec<Value> = (0..16)
            .map(|i| json!({ "prefix": format!("{i:x}"), "hash_hex": hash('0'), "item_count": 0 }))
            .collect();
        too_many_children.push(json!({ "prefix": "0", "hash_hex": hash('0'), "item_count": 0 }));
        let over_cap = json!({
            "prefix": "",
            "hash_hex": hash('a'),
            "item_count": 0,
            "children": too_many_children
        });
        assert_eq!(project_node(200, "", over_cap.to_string().as_bytes()), None);
    }

    #[test]
    fn projects_valid_merkle_leaves_and_enforces_bucket_and_schema_bounds() {
        let id1 = "bookmark-alpha";
        let prefix = leaf_prefix_for(id1);
        let id2 = find_second_id_with_prefix(&prefix, id1);

        let wire = json!([
            {
                "id": id1,
                "version": 2,
                "cursor": 10,
                "deleted": false,
                "content_sha256": hash('1')
            },
            {
                "id": id2,
                "version": 3,
                "cursor": 12,
                "deleted": true,
                "content_sha256": ""
            }
        ]);
        assert_eq!(
            project_leaves(200, &prefix, wire.to_string().as_bytes()),
            Some(json!({
                "prefix": prefix,
                "leaves": wire
            }))
        );

        // Deleted leaf with 64-hex hash is also allowed
        let deleted_with_hash = json!([
            {
                "id": id1,
                "version": 2,
                "cursor": 10,
                "deleted": true,
                "content_sha256": hash('2')
            }
        ]);
        assert!(project_leaves(200, &prefix, deleted_with_hash.to_string().as_bytes()).is_some());

        // Non-2xx -> Some(Null)
        assert_eq!(project_leaves(404, &prefix, br#"{"error":"not_found"}"#), Some(Value::Null));
        assert_eq!(project_leaves(503, &prefix, b""), Some(Value::Null));

        // 204 -> None
        assert_eq!(project_leaves(204, &prefix, b""), None);

        // Invalid expected_prefix
        assert_eq!(project_leaves(200, "aa", b"[]"), None);
        assert_eq!(project_leaves(200, "", b"[]"), None);

        // Live object with empty content_sha256 rejected
        let live_empty_hash = json!([
            {
                "id": id1,
                "version": 1,
                "cursor": 1,
                "deleted": false,
                "content_sha256": ""
            }
        ]);
        assert_eq!(
            project_leaves(200, &prefix, live_empty_hash.to_string().as_bytes()),
            None
        );

        // Unknown field (e.g. untrusted raw value/url) rejected
        let with_value = json!([
            {
                "id": id1,
                "version": 1,
                "cursor": 1,
                "deleted": false,
                "content_sha256": hash('1'),
                "value": { "url": "https://secret.example" }
            }
        ]);
        assert_eq!(project_leaves(200, &prefix, with_value.to_string().as_bytes()), None);

        // Wrong bucket prefix rejected (SHA256(id)[..3] != expected_prefix)
        let wrong_prefix = if prefix == "000" { "001" } else { "000" };
        let valid_single = json!([
            {
                "id": id1,
                "version": 1,
                "cursor": 1,
                "deleted": false,
                "content_sha256": hash('1')
            }
        ]);
        assert_eq!(
            project_leaves(200, wrong_prefix, valid_single.to_string().as_bytes()),
            None
        );

        // Duplicate ID rejected
        let dup_id = json!([
            {
                "id": id1,
                "version": 1,
                "cursor": 1,
                "deleted": false,
                "content_sha256": hash('1')
            },
            {
                "id": id1,
                "version": 2,
                "cursor": 2,
                "deleted": false,
                "content_sha256": hash('2')
            }
        ]);
        assert_eq!(project_leaves(200, &prefix, dup_id.to_string().as_bytes()), None);

        // Invalid ID rejected
        let bad_id = json!([
            {
                "id": "../escape",
                "version": 1,
                "cursor": 1,
                "deleted": true,
                "content_sha256": ""
            }
        ]);
        let escape_prefix = leaf_prefix_for("../escape");
        assert_eq!(project_leaves(200, &escape_prefix, bad_id.to_string().as_bytes()), None);

        // Version or cursor exceeding JS MAX_SAFE_INT rejected
        let bad_version = json!([
            {
                "id": id1,
                "version": MAX_SAFE_INT + 1,
                "cursor": 1,
                "deleted": false,
                "content_sha256": hash('1')
            }
        ]);
        assert_eq!(project_leaves(200, &prefix, bad_version.to_string().as_bytes()), None);

        let bad_cursor = json!([
            {
                "id": id1,
                "version": 1,
                "cursor": MAX_SAFE_INT + 1,
                "deleted": false,
                "content_sha256": hash('1')
            }
        ]);
        assert_eq!(project_leaves(200, &prefix, bad_cursor.to_string().as_bytes()), None);

        // Non-array JSON rejected
        assert_eq!(
            project_leaves(200, &prefix, br#"{"prefix":"000","leaves":[]}"#),
            None
        );
    }
}
