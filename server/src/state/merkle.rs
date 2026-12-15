//! 16-way hex-prefix Merkle tree over canonical account objects for O(log N) 2-PC delta sync.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MERKLE_DEPTH: usize = 3; // 루트(0) -> 16(1) -> 256(2) -> 4096 버킷(3)

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestHex(pub [u8; 32]);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MerkleNodeView {
    pub prefix: String,        // "" (root) | "0".."f" | "00".."ff"
    pub hash_hex: String,      // SHA-256 hex
    pub item_count: usize,
    pub children: Vec<MerkleChildSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MerkleChildSummary {
    pub prefix: String,
    pub hash_hex: String,
    pub item_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MerkleLeafEntry {
    pub id: String,
    pub version: u64,
    pub cursor: u64,
    pub deleted: bool,
    pub content_sha256: String,
}

/// Computes deterministic leaf hash for an object.
/// Leaf hash = SHA-256("naru-merkle-leaf-v1\0" || id || "\0" || version_be || deleted_u8 || canonical_json_bytes)
pub fn compute_leaf_hash(
    id: &str,
    version: u64,
    deleted: bool,
    value: Option<&serde_json::Value>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"naru-merkle-leaf-v1\0");
    hasher.update(id.as_bytes());
    hasher.update(b"\0");
    hasher.update(version.to_be_bytes());
    hasher.update([if deleted { 1u8 } else { 0u8 }]);
    if let Some(val) = value {
        if let Ok(bytes) = serde_json::to_vec(val) {
            hasher.update(&bytes);
        }
    }
    hasher.finalize().into()
}

/// Canonical mapping of an object id to a 64-char lowercase hex string.
pub fn object_merkle_key(id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    format!("{:064x}", hasher.finalize())
}

/// Computes a Merkle node view at `prefix` (empty string for root).
/// Executed in a single pass O(N) over account objects with bottom-up aggregation.
pub fn compute_merkle_node(
    account: &crate::state::Account,
    prefix: &str,
) -> Result<MerkleNodeView, crate::state::Failure> {
    if prefix.len() > MERKLE_DEPTH || !prefix.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(crate::state::Failure::new(400, "invalid_merkle_prefix"));
    }
    let norm_prefix = prefix.to_ascii_lowercase();

    if norm_prefix.len() == MERKLE_DEPTH {
        let leaves = list_leaves_internal(account, &norm_prefix);
        let count = leaves.len();
        if count == 0 {
            let empty_hash = format!("{:064x}", Sha256::digest(b"naru-merkle-empty-v1\0"));
            return Ok(MerkleNodeView {
                prefix: norm_prefix,
                hash_hex: empty_hash,
                item_count: 0,
                children: Vec::new(),
            });
        }
        let mut hasher = Sha256::new();
        hasher.update(b"naru-merkle-bucket-v1\0");
        for leaf in &leaves {
            let leaf_hash = compute_leaf_hash(
                &leaf.id,
                leaf.version,
                leaf.deleted,
                account.object_value(&leaf.id),
            );
            hasher.update(leaf_hash);
            hasher.update(b"\n");
        }
        return Ok(MerkleNodeView {
            prefix: norm_prefix,
            hash_hex: format!("{:064x}", hasher.finalize()),
            item_count: count,
            children: Vec::new(),
        });
    }

    // Single O(N) pass to collect and bucket objects under norm_prefix
    struct LeafItem {
        id: String,
        leaf_hash: [u8; 32],
    }

    let mut buckets: std::collections::HashMap<String, Vec<LeafItem>> =
        std::collections::HashMap::new();

    for obj in account.all_objects() {
        let key = object_merkle_key(obj.id());
        if key.starts_with(&norm_prefix) {
            let bucket_prefix = key[..MERKLE_DEPTH].to_string();
            let leaf_hash = compute_leaf_hash(
                obj.id(),
                obj.version(),
                obj.deleted(),
                obj.value(),
            );
            buckets.entry(bucket_prefix).or_default().push(LeafItem {
                id: obj.id().to_string(),
                leaf_hash,
            });
        }
    }

    let empty_bucket_hash = format!("{:064x}", Sha256::digest(b"naru-merkle-empty-v1\0"));

    // Compute all bucket hashes at MERKLE_DEPTH under norm_prefix
    // Map prefix -> (hash_hex, item_count)
    let mut current_level: std::collections::HashMap<String, (String, usize)> =
        std::collections::HashMap::new();

    // Helper to generate all hex suffixes of a given length
    fn generate_prefixes(base: &str, target_len: usize, out: &mut Vec<String>) {
        if base.len() == target_len {
            out.push(base.to_string());
            return;
        }
        for i in 0..16 {
            generate_prefixes(&format!("{}{:x}", base, i), target_len, out);
        }
    }

    let mut depth3_prefixes = Vec::new();
    generate_prefixes(&norm_prefix, MERKLE_DEPTH, &mut depth3_prefixes);

    for p in depth3_prefixes {
        if let Some(mut items) = buckets.remove(&p) {
            items.sort_by(|a, b| a.id.cmp(&b.id));
            let mut hasher = Sha256::new();
            hasher.update(b"naru-merkle-bucket-v1\0");
            for item in &items {
                hasher.update(item.leaf_hash);
                hasher.update(b"\n");
            }
            let count = items.len();
            current_level.insert(p, (format!("{:064x}", hasher.finalize()), count));
        } else {
            current_level.insert(p, (empty_bucket_hash.clone(), 0));
        }
    }

    // Bottom-up aggregation from depth 2 down to norm_prefix.len()
    let mut children_map: std::collections::HashMap<String, Vec<MerkleChildSummary>> =
        std::collections::HashMap::new();

    for depth in (norm_prefix.len()..MERKLE_DEPTH).rev() {
        let mut level_prefixes = Vec::new();
        generate_prefixes(&norm_prefix, depth, &mut level_prefixes);

        let mut next_level: std::collections::HashMap<String, (String, usize)> =
            std::collections::HashMap::new();

        for p in level_prefixes {
            let mut hasher = Sha256::new();
            hasher.update(b"naru-merkle-node-v1\0");
            let mut total_items = 0;
            let mut children = Vec::with_capacity(16);

            for i in 0..16 {
                let child_prefix = format!("{}{:x}", p, i);
                let (child_hash, child_count) = current_level
                    .get(&child_prefix)
                    .cloned()
                    .unwrap_or_else(|| (empty_bucket_hash.clone(), 0));
                total_items += child_count;
                hasher.update(child_prefix.as_bytes());
                hasher.update(b":");
                hasher.update(child_hash.as_bytes());
                hasher.update(b"\n");
                children.push(MerkleChildSummary {
                    prefix: child_prefix,
                    hash_hex: child_hash,
                    item_count: child_count,
                });
            }

            let node_hash = format!("{:064x}", hasher.finalize());
            if p == norm_prefix {
                children_map.insert(p.clone(), children);
            }
            next_level.insert(p, (node_hash, total_items));
        }
        current_level = next_level;
    }

    let (root_hash, total_items) = current_level
        .get(&norm_prefix)
        .cloned()
        .unwrap_or((empty_bucket_hash, 0));

    let children = children_map.remove(&norm_prefix).unwrap_or_default();

    Ok(MerkleNodeView {
        prefix: norm_prefix,
        hash_hex: root_hash,
        item_count: total_items,
        children,
    })
}

/// Lists leaf metadata entries under a given prefix.
pub fn list_merkle_leaves(
    account: &crate::state::Account,
    prefix: &str,
) -> Result<Vec<MerkleLeafEntry>, crate::state::Failure> {
    if prefix.len() > MERKLE_DEPTH || !prefix.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(crate::state::Failure::new(400, "invalid_merkle_prefix"));
    }
    let norm_prefix = prefix.to_ascii_lowercase();
    Ok(list_leaves_internal(account, &norm_prefix))
}

fn list_leaves_internal(
    account: &crate::state::Account,
    prefix: &str,
) -> Vec<MerkleLeafEntry> {
    let mut entries = Vec::new();
    for obj in account.all_objects() {
        let key = object_merkle_key(obj.id());
        if key.starts_with(prefix) {
            let content_sha256 = if let Some(val) = obj.value() {
                if let Ok(bytes) = serde_json::to_vec(val) {
                    format!("{:064x}", Sha256::digest(&bytes))
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            entries.push(MerkleLeafEntry {
                id: obj.id().to_string(),
                version: obj.version(),
                cursor: obj.cursor(),
                deleted: obj.deleted(),
                content_sha256,
            });
        }
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}
