use crate::ai_workspace::replace_file;
use crate::memory::detect_secret;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const FILE_NAME: &str = "episodic-memory.json";
const FORMAT_VERSION: u16 = 1;
const DEFAULT_RETENTION_DAYS: u16 = 30;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_RUNS: usize = 256;
const MAX_ITEMS: usize = 256;
const MAX_FACTS_PER_RUN: usize = 16;
const MAX_SOURCE_ID_BYTES: usize = 160;
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const UNREADABLE: &str = "일화 기억 파일을 읽을 수 없습니다. 기존 파일을 보존합니다.";
const SAVE_FAILED: &str = "일화 기억을 저장하지 못했습니다. 이전 파일을 보존합니다.";

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Fact {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct EpisodeRun {
    conversation_id: String,
    run_id: String,
    row_id: u64,
    row_at: i64,
    at_ms: u64,
    facts: Vec<Fact>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Data {
    version: u16,
    enabled: bool,
    retention_days: u16,
    runs: Vec<EpisodeRun>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            enabled: false,
            retention_days: DEFAULT_RETENTION_DAYS,
            runs: Vec::new(),
        }
    }
}

impl Data {
    fn prune(&mut self, now_ms: u64) {
        if self.retention_days != 0 {
            let keep_ms = u64::from(self.retention_days) * DAY_MS;
            self.runs
                .retain(|run| now_ms.saturating_sub(run.at_ms) < keep_ms);
        }
        self.runs.sort_by_key(|run| Reverse(run.at_ms));
        // Keep live facts until expiry or explicit deletion. Empty runs only
        // suppress duplicate completion events and may be evicted when full.
        let live = self.runs.iter().filter(|run| !run.facts.is_empty()).count();
        let mut tombstones = MAX_RUNS.saturating_sub(live);
        self.runs.retain(|run| {
            if !run.facts.is_empty() {
                return true;
            }
            if tombstones == 0 {
                return false;
            }
            tombstones -= 1;
            true
        });
    }
}

pub struct Episodes {
    directory: PathBuf,
    data: Data,
    error: Option<String>,
    blocked: bool,
    retry_expiry_ms: u64,
}

impl Episodes {
    pub fn load(data_dir: &Path, now_ms: u64) -> Self {
        let directory = data_dir.join("ai");
        let mut store = Self {
            directory,
            data: Data::default(),
            error: None,
            blocked: false,
            retry_expiry_ms: 0,
        };
        match read(&store.directory.join(FILE_NAME)) {
            Ok(Some(data)) => {
                let mut pruned = data.clone();
                pruned.prune(now_ms);
                if data != pruned {
                    store.error = store.write(&pruned).err();
                }
                store.data = pruned;
            }
            Ok(None) => {}
            Err(()) => {
                store.error = Some(UNREADABLE.to_owned());
                store.blocked = true;
            }
        }
        store
    }

    pub fn next_expiry(&self) -> Option<u64> {
        let days = self.data.retention_days;
        let oldest = self.data.runs.last()?;
        (days != 0).then(|| {
            oldest
                .at_ms
                .saturating_add(u64::from(days) * DAY_MS)
                .max(self.retry_expiry_ms)
        })
    }

    pub fn expire_if_due(&mut self, now_ms: u64) -> bool {
        if self.next_expiry().is_none_or(|when| when > now_ms) {
            return false;
        }
        let mut data = self.data.clone();
        data.prune(now_ms);
        self.retry_expiry_ms = if self.commit(data).is_ok() {
            0
        } else {
            now_ms.saturating_add(60_000)
        };
        true
    }

    pub fn enabled(&self) -> bool {
        self.data.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        let mut data = self.data.clone();
        data.enabled = enabled;
        self.commit(data)
    }

    pub fn set_retention(&mut self, days: u16, now_ms: u64) -> Result<(), String> {
        if !valid_retention(days) {
            return Err("일화 기억 보관 기간은 30일, 90일, 무기한 중 선택할 수 있습니다.".into());
        }
        let mut data = self.data.clone();
        data.retention_days = days;
        data.prune(now_ms);
        self.commit(data)
    }

    pub fn record(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        row_id: u64,
        row_at: i64,
        facts: &[String],
        now_ms: u64,
    ) -> Result<(), String> {
        let mut data = self.data.clone();
        data.prune(now_ms);
        if !data.enabled
            || data
                .runs
                .iter()
                .any(|run| run.conversation_id == conversation_id && run.run_id == run_id)
        {
            return self.commit(data);
        }
        if !valid_source_id(conversation_id) || !valid_source_id(run_id) {
            return Err("일화 기억을 저장할 대화 또는 실행을 확인할 수 없습니다.".into());
        }

        let mut accepted: Vec<Fact> = Vec::new();
        for text in facts.iter().take(MAX_FACTS_PER_RUN) {
            if text.chars().count() > crate::memory::MAX_TEXT_CHARS {
                continue;
            }
            let text = text.trim();
            if !text.is_empty()
                && detect_secret(text).is_none()
                && !accepted.iter().any(|fact| fact.text == text)
            {
                accepted.push(Fact {
                    id: Uuid::new_v4().simple().to_string(),
                    text: text.to_owned(),
                });
            }
        }

        if !accepted.is_empty() {
            let count = data.runs.iter().map(|run| run.facts.len()).sum::<usize>();
            if count.saturating_add(accepted.len()) > MAX_ITEMS {
                self.commit(data)?;
                return Err(format!("일화 기억 {MAX_ITEMS}개 한도에 도달했습니다. 이전 일화를 지우면 새 사실을 보관할 수 있습니다."));
            }
            data.runs.insert(
                0,
                EpisodeRun {
                    conversation_id: conversation_id.to_owned(),
                    run_id: run_id.to_owned(),
                    row_id,
                    row_at,
                    at_ms: now_ms,
                    facts: accepted,
                },
            );
            data.prune(now_ms);
        }
        self.commit(data)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), String> {
        let mut data = self.data.clone();
        for run in &mut data.runs {
            // Retain the run so a retry cannot recreate a deleted fact.
            run.facts.retain(|fact| fact.id != id);
        }
        self.commit(data)
    }

    pub fn fact(&self, id: &str) -> Option<(&str, u64, i64, &str)> {
        self.data.runs.iter().find_map(|run| {
            let fact = run.facts.iter().find(|fact| fact.id == id)?;
            Some((
                &run.conversation_id[..],
                run.row_id,
                run.row_at,
                &fact.text[..],
            ))
        })
    }

    /// The retained facts with the exact user rows they came from.
    pub(crate) fn recall_facts(&self) -> impl Iterator<Item = (&str, &str, &str, u64, i64)> {
        self.data.runs.iter().flat_map(|run| {
            run.facts.iter().map(move |fact| {
                (
                    fact.id.as_str(),
                    fact.text.as_str(),
                    run.conversation_id.as_str(),
                    run.row_id,
                    run.row_at,
                )
            })
        })
    }

    /// Newest first. Consumers choose their own time window and fact count.
    pub(crate) fn recent_facts(
        &self,
        after_ms: u64,
    ) -> impl Iterator<Item = (&str, &str, &str, u64)> {
        self.data
            .runs
            .iter()
            .take_while(move |run| run.at_ms > after_ms)
            .flat_map(|run| {
                run.facts.iter().map(move |fact| {
                    (
                        fact.id.as_str(),
                        fact.text.as_str(),
                        run.conversation_id.as_str(),
                        run.at_ms,
                    )
                })
            })
    }

    pub fn view(&self) -> Value {
        let items: Vec<Value> = self
            .data
            .runs
            .iter()
            .flat_map(|run| {
                run.facts.iter().map(move |fact| {
                    json!({
                        "id": fact.id,
                        "conversation_id": run.conversation_id,
                        "row_id": run.row_id,
                        "row_at": run.row_at,
                        "text": fact.text,
                        "at_ms": run.at_ms,
                    })
                })
            })
            .collect();
        json!({
            "enabled": self.data.enabled,
            "retention_days": self.data.retention_days,
            "items": items,
            "error": self.error,
        })
    }

    fn commit(&mut self, data: Data) -> Result<(), String> {
        if self.blocked {
            return Err(UNREADABLE.to_owned());
        }
        if self.data == data && self.error.is_none() {
            return Ok(());
        }
        match self.write(&data) {
            Ok(()) => {
                self.data = data;
                self.error = None;
                Ok(())
            }
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn write(&self, data: &Data) -> Result<(), String> {
        let bytes = serde_json::to_vec(data).map_err(|_| SAVE_FAILED.to_owned())?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(SAVE_FAILED.to_owned());
        }
        fs::create_dir_all(&self.directory).map_err(|_| SAVE_FAILED.to_owned())?;
        let target = self.directory.join(FILE_NAME);
        let temporary = self
            .directory
            .join(format!("{FILE_NAME}.tmp-{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| SAVE_FAILED.to_owned())?;
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if written
            .and_then(|()| replace_file(&temporary, &target))
            .is_err()
        {
            let _ = fs::remove_file(&temporary);
            return Err(SAVE_FAILED.to_owned());
        }
        Ok(())
    }
}

fn valid_retention(days: u16) -> bool {
    matches!(days, 0 | DEFAULT_RETENTION_DAYS | 90)
}

fn valid_source_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_SOURCE_ID_BYTES && !id.chars().any(char::is_control)
}

fn read(path: &Path) -> Result<Option<Data>, ()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_FILE_BYTES as u64 => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(()),
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| ())?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(());
    }
    parse(&bytes).map(Some).ok_or(())
}

fn parse(bytes: &[u8]) -> Option<Data> {
    let data: Data = serde_json::from_slice(bytes).ok()?;
    (data.version == FORMAT_VERSION && valid_retention(data.retention_days)).then_some(data)
}

pub(crate) fn read_search_facts(
    open: &mut impl FnMut(&str) -> Result<Option<File>, String>,
    now_ms: u64,
) -> Result<Vec<Fact>, String> {
    let Some(mut data) = crate::memory::read_search_data(open(FILE_NAME)?, MAX_FILE_BYTES, parse)?
    else {
        return Ok(Vec::new());
    };
    data.prune(now_ms);
    let mut ids = HashSet::new();
    let valid = data.runs.len() <= MAX_RUNS
        && data.runs.iter().all(|run| {
            valid_source_id(&run.conversation_id)
                && valid_source_id(&run.run_id)
                && run.facts.len() <= MAX_FACTS_PER_RUN
                && run.facts.iter().all(|fact| {
                    !fact.id.is_empty()
                        && fact.id.len() <= MAX_SOURCE_ID_BYTES
                        && fact
                            .id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                        && !fact.text.trim().is_empty()
                        && ids.insert(fact.id.as_str())
                })
        });
    if !valid || ids.len() > MAX_ITEMS {
        return Err(UNREADABLE.to_owned());
    }
    // The extraction switch controls recording future facts. Saved facts
    // remain searchable until they expire or the user deletes them.
    Ok(data.runs.into_iter().flat_map(|run| run.facts).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("episodic-memory-{}", Uuid::new_v4()));
            fs::create_dir_all(path.join("ai")).unwrap();
            Self(path)
        }

        fn load(&self, now_ms: u64) -> Episodes {
            Episodes::load(&self.0, now_ms)
        }

        fn file(&self) -> PathBuf {
            self.0.join("ai").join(FILE_NAME)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record(store: &mut Episodes, run: &str, now_ms: u64, facts: &[&str]) {
        let facts: Vec<String> = facts.iter().map(|fact| (*fact).to_owned()).collect();
        store
            .record("conversation-1", run, 42, 123, &facts, now_ms)
            .unwrap();
    }

    #[test]
    fn legacy_profile_defaults_to_off_without_touching_manual_memory() {
        let dir = TestDir::new();
        let manual = dir.0.join("ai").join("memory.json");
        fs::write(&manual, br#"{"enabled":true}"#).unwrap();
        let mut store = dir.load(0);
        record(&mut store, "disabled", 0, &["회의 내용을 요약했다."]);

        assert_eq!(
            store.view(),
            json!({"enabled": false, "retention_days": 30, "items": [], "error": null})
        );
        assert!(!dir.file().exists());
        store.set_enabled(true).unwrap();
        assert_eq!(fs::read(manual).unwrap(), br#"{"enabled":true}"#);
    }

    #[test]
    fn settings_and_newest_first_records_survive_restart() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        store.set_retention(90, 0).unwrap();
        record(&mut store, "first", 1, &["첫 회의 내용을 정리했다."]);
        record(
            &mut store,
            "second",
            2,
            &["두 번째 회의에 자료를 추가했다."],
        );
        let view = store.view();

        let loaded = dir.load(3);
        assert!(loaded.enabled());
        assert_eq!(loaded.view(), view);
        assert_eq!(view["retention_days"], 90);
        assert_eq!(
            view["items"][0],
            json!({
                "id": view["items"][0]["id"], "conversation_id": "conversation-1", "row_id": 42,
                "row_at": 123, "text": "두 번째 회의에 자료를 추가했다.", "at_ms": 2,
            })
        );
    }

    #[test]
    fn repeated_runs_and_facts_are_deduplicated_and_secrets_are_skipped() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        record(
            &mut store,
            "first",
            1,
            &[
                " 회의 자료를 정리했다. ",
                "회의 자료를 정리했다.",
                "카드 4111 1111 1111 1111 로 결제",
            ],
        );
        let before = store.view();
        let mut restarted = dir.load(1);
        record(&mut restarted, "first", 2, &["재시도에서 나온 내용"]);
        assert_eq!(restarted.view(), before);
        assert_eq!(before["items"].as_array().unwrap().len(), 1);
        assert_eq!(before["items"][0]["text"], "회의 자료를 정리했다.");
        assert!(!fs::read_to_string(dir.file())
            .unwrap()
            .contains("4111 1111 1111 1111"));
    }

    #[test]
    fn deletion_survives_restart_and_prevents_run_replay() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        record(&mut store, "first", 1, &["삭제할 회의 기록"]);
        let view = store.view();
        let id = view["items"][0]["id"].as_str().unwrap();
        assert_eq!(
            store.fact(id),
            Some(("conversation-1", 42, 123, "삭제할 회의 기록"))
        );
        store.delete(id).unwrap();
        let mut restarted = dir.load(1);
        record(&mut restarted, "first", 2, &["삭제할 회의 기록"]);
        assert_eq!(restarted.fact(id), None);
        assert_eq!(restarted.view()["items"], json!([]));
        assert!(!fs::read_to_string(dir.file())
            .unwrap()
            .contains("삭제할 회의 기록"));
    }

    #[test]
    fn retention_expires_on_load_record_and_setting_change() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        record(&mut store, "first", 0, &["첫 기록"]);
        let mut store = dir.load(30 * DAY_MS);
        assert_eq!(store.view()["items"], json!([]));
        assert_eq!(dir.load(0).view()["items"], json!([]));

        record(&mut store, "second", 31 * DAY_MS, &["두 번째 기록"]);
        record(&mut store, "third", 61 * DAY_MS, &["세 번째 기록"]);
        assert_eq!(store.view()["items"].as_array().unwrap().len(), 1);
        assert_eq!(store.view()["items"][0]["text"], "세 번째 기록");

        store.set_retention(0, 91 * DAY_MS).unwrap();
        let mut store = dir.load(200 * DAY_MS);
        assert_eq!(store.view()["items"].as_array().unwrap().len(), 1);
        store.set_retention(90, 200 * DAY_MS).unwrap();
        assert_eq!(store.view()["items"], json!([]));
    }

    #[test]
    fn full_store_preserves_existing_facts_until_space_is_freed() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        store.set_retention(0, 0).unwrap();
        record(&mut store, "oldest", 0, &["첫 기록"]);
        store.data.runs[0]
            .facts
            .extend((1..MAX_ITEMS).map(|i| Fact {
                id: format!("f{i}"),
                text: format!("메모 {i}"),
            }));
        assert!(store
            .record("chat", "new", 1, 1, &["추가".into()], DAY_MS)
            .is_err());
        assert_eq!(store.view()["items"][0]["text"], "첫 기록");
        store.delete("f1").unwrap();
        record(&mut store, "new", DAY_MS, &["추가"]);
        assert_eq!(
            dir.load(DAY_MS).view()["items"].as_array().unwrap().len(),
            MAX_ITEMS
        );
    }

    #[test]
    fn expiration_while_open_removes_the_fact_from_disk() {
        let dir = TestDir::new();
        let mut store = dir.load(0);
        store.set_enabled(true).unwrap();
        record(&mut store, "old", 7, &["사실"]);
        assert_eq!(store.next_expiry(), Some(30 * DAY_MS + 7));
        assert!(!store.expire_if_due(30 * DAY_MS + 6));
        assert!(store.expire_if_due(30 * DAY_MS + 7));
        assert_eq!(store.next_expiry(), None);
        assert_eq!(dir.load(7).view()["items"], json!([]));
    }

    #[test]
    fn unreadable_store_preserves_original_data() {
        let dir = TestDir::new();
        fs::write(dir.file(), b"damaged").unwrap();
        let mut store = dir.load(0);
        assert_eq!(store.view()["error"], UNREADABLE);
        assert!(store.set_enabled(true).is_err());
        assert!(!store.enabled());
        assert_eq!(fs::read(dir.file()).unwrap(), b"damaged");
    }
}
