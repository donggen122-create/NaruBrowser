use super::{check_version, next_counter, take_page, Account, Bound, Failure};
use serde::{Deserialize, Serialize};

const MAX_MEMORY_COPIES: usize = 2048;
const MAX_TEXT_CHARS: usize = 500;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryCopy {
    version: u64,
    text: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct MemoryCopyView<'a> {
    id: &'a str,
    version: u64,
    deleted: bool,
    text: Option<&'a str>,
}

impl<'a> MemoryCopyView<'a> {
    fn new(id: &'a str, copy: Option<&'a MemoryCopy>) -> Self {
        Self {
            id,
            version: copy.map_or(0, |copy| copy.version),
            deleted: copy.is_some_and(|copy| copy.text.is_none()),
            text: copy.and_then(|copy| copy.text.as_deref()),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct MemoryCopies<'a> {
    items: Vec<MemoryCopyView<'a>>,
    next_after: Option<&'a str>,
}

impl Account {
    pub(crate) fn memory_copy<'a>(&'a self, id: &'a str) -> MemoryCopyView<'a> {
        MemoryCopyView::new(id, self.memory_copies.get(id))
    }

    pub(crate) fn memory_copies(&self, after: Option<&str>) -> MemoryCopies<'_> {
        let start = after.map_or(Bound::Unbounded, Bound::Excluded);
        let matches = self
            .memory_copies
            .range::<str, _>((start, Bound::Unbounded))
            .map(|(id, copy)| MemoryCopyView::new(id, Some(copy)));
        let (items, next_after) = take_page(matches, |copy| copy.id);
        MemoryCopies { items, next_after }
    }

    pub(crate) fn write_memory_copy<'a>(
        &'a mut self,
        id: &'a str,
        expected: u64,
        text: Option<&str>,
    ) -> Result<(MemoryCopyView<'a>, bool), Failure> {
        if text.is_none() && expected == 0 {
            return Err(Failure::new(400, "invalid_version"));
        }
        let text = text.map(checked_text).transpose()?;
        let current = self.memory_copy(id);
        check_version(current.version, expected)?;
        if text.is_none() && current.deleted {
            return Ok((self.memory_copy(id), false));
        }
        if current.version == 0 && self.memory_copies.len() >= MAX_MEMORY_COPIES {
            return Err(Failure::new(507, "memory_copy_capacity"));
        }
        let version = next_counter(current.version)?;
        self.memory_copies.insert(
            id.to_owned(),
            MemoryCopy {
                version,
                text: text.map(str::to_owned),
            },
        );
        Ok((self.memory_copy(id), true))
    }

    pub(super) fn valid_memory_copies(&self) -> bool {
        self.memory_copies.len() <= MAX_MEMORY_COPIES
            && self.memory_copies.iter().all(|(id, copy)| {
                checked_memory_id(id).is_ok()
                    && copy.version > 0
                    && copy
                        .text
                        .as_deref()
                        .is_none_or(|text| checked_text(text).is_ok_and(|trimmed| trimmed == text))
            })
    }
}

pub(crate) fn checked_memory_id(id: &str) -> Result<&str, Failure> {
    if id.strip_prefix("m_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    }) {
        Ok(id)
    } else {
        Err(Failure::new(400, "invalid_id"))
    }
}

fn checked_text(input: &str) -> Result<&str, Failure> {
    let text = input.trim();
    if text.is_empty()
        || text.chars().count() > MAX_TEXT_CHARS
        || input
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        Err(Failure::new(400, "invalid_memory_text"))
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SecretHash;

    #[test]
    fn capacity_counts_tombstones_and_allows_updates() {
        let mut account = Account::new(SecretHash::parse(&"A".repeat(43)).unwrap());
        for i in 0..MAX_MEMORY_COPIES {
            let id = format!("m_{i:032x}");
            assert!(account.write_memory_copy(&id, 0, Some("메모리")).is_ok());
        }
        let first = format!("m_{:032x}", 0);
        assert!(account.write_memory_copy(&first, 1, None).is_ok());
        let overflow = format!("m_{MAX_MEMORY_COPIES:032x}");
        let err = account
            .write_memory_copy(&overflow, 0, Some("새 메모리"))
            .err()
            .unwrap();
        assert_eq!((err.status, err.error), (507, "memory_copy_capacity"));
        assert_eq!(account.memory_copy(&overflow).version, 0);
        assert!(account.write_memory_copy(&first, 2, Some("복구")).is_ok());
        assert!(account.valid_memory_copies());
    }
}
