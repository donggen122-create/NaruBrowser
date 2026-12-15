//! Stores consolidated memories and their rollback history in the local profile.

use crate::agent_rt::dream::Proposal;
use crate::ai_workspace::replace_file;
use crate::memory::{detect_secret, MAX_TEXT_CHARS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const FILE_NAME: &str = "dreams.json";
const VERSION: u16 = 1;
const MAX_TOPICS: usize = 128;
const MAX_HISTORY: usize = 20;
const MAX_TOPIC_CHARS: usize = 80;
const MAX_SOURCES: usize = 32;
const MAX_ID_BYTES: usize = 160;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const UNREADABLE: &str = "기억 정리 파일을 읽을 수 없습니다. 기존 파일을 보존합니다.";
const SAVE_FAILED: &str = "기억 정리 결과를 저장하지 못했습니다. 이전 파일을 보존합니다.";
const INVALID: &str = "기억 정리 결과에 저장할 수 없는 내용이 있습니다.";
const STALE: &str = "되돌릴 수 있는 최신 기억 정리 결과가 바뀌었습니다.";

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Topic {
    pub topic: String,
    pub text: String,
    pub source_ids: Vec<String>,
}

impl Topic {
    fn new(proposal: &Proposal) -> Option<Self> {
        if proposal.source_ids.len() > MAX_SOURCES
            || !valid_line(&proposal.topic, MAX_TOPIC_CHARS)
            || !valid_line(&proposal.text, MAX_TEXT_CHARS)
        {
            return None;
        }
        let mut source_ids = proposal.source_ids.clone();
        source_ids.sort_unstable();
        source_ids.dedup();
        let topic = Self {
            topic: proposal.topic.trim().to_owned(),
            text: proposal.text.trim().to_owned(),
            source_ids,
        };
        topic.valid().then_some(topic)
    }

    fn valid(&self) -> bool {
        single_line(&self.topic, MAX_TOPIC_CHARS)
            && single_line(&self.text, MAX_TEXT_CHARS)
            && detect_secret(&format!("{}\n{}", self.topic, self.text)).is_none()
            && (2..=MAX_SOURCES).contains(&self.source_ids.len())
            && self
                .source_ids
                .iter()
                .all(|id| valid_id(id) && (valid_uuid(id) || detect_secret(id).is_none()))
            && self.source_ids.windows(2).all(|pair| pair[0] < pair[1])
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    before: Option<Topic>,
    after: Topic,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Run {
    id: String,
    at_ms: u64,
    input: String,
    model: String,
    automatic: bool,
    reverted: bool,
    changes: BTreeMap<String, Change>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u16,
    automatic: bool,
    last_run_ms: u64,
    last_input: String,
    topics: BTreeMap<String, Topic>,
    // Commit order, with the most recent change first regardless of clock changes.
    history: Vec<Run>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: VERSION,
            automatic: false,
            last_run_ms: 0,
            last_input: String::new(),
            topics: BTreeMap::new(),
            history: Vec::new(),
        }
    }
}

impl Data {
    fn valid(&self) -> bool {
        self.version == VERSION
            && (valid_input(&self.last_input)
                || (self.last_input.is_empty() && self.last_run_ms == 0 && self.history.is_empty()))
            && self.topics.len() <= MAX_TOPICS
            && self
                .topics
                .iter()
                .all(|(key, topic)| topic.valid() && *key == topic_key(&topic.topic))
            && self.history.len() <= MAX_HISTORY
            && valid_history(&self.history)
    }

    fn latest_active(&self) -> Option<&Run> {
        self.history.iter().find(|run| !run.reverted)
    }

    fn matches_after(&self, run: &Run) -> bool {
        run.changes
            .iter()
            .all(|(key, change)| self.topics.get(key) == Some(&change.after))
    }

    fn repeats_reverted_change(&self, key: &str, topic: &Topic) -> bool {
        self.history
            .iter()
            .filter(|run| run.reverted)
            .filter_map(|run| run.changes.get(key))
            .any(|change| {
                change.after.text == topic.text && change.after.source_ids == topic.source_ids
            })
    }
}

pub(crate) struct Dreams {
    path: PathBuf,
    data: Data,
    error: Option<String>,
    blocked: bool,
}

impl Dreams {
    pub(crate) fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("ai").join(FILE_NAME);
        match read(&path) {
            Ok(data) => Self {
                path,
                data: data.unwrap_or_default(),
                error: None,
                blocked: false,
            },
            Err(()) => Self {
                path,
                data: Data::default(),
                error: Some(UNREADABLE.to_owned()),
                blocked: true,
            },
        }
    }

    pub(crate) fn automatic(&self) -> bool {
        self.data.automatic
    }

    pub(crate) fn last_run_ms(&self) -> u64 {
        self.data.last_run_ms
    }

    pub(crate) fn last_input(&self) -> &str {
        &self.data.last_input
    }

    pub(crate) fn already_processed(&self, input_hash: &str) -> bool {
        input_hash == self.last_input()
            || self
                .data
                .history
                .iter()
                .any(|run| run.reverted && run.input == input_hash)
    }

    pub(crate) fn set_automatic(&mut self, enabled: bool) -> Result<(), String> {
        let mut data = self.data.clone();
        data.automatic = enabled;
        self.commit(data)
    }

    pub(crate) fn apply(
        &mut self,
        proposals: &[Proposal],
        input_hash: &str,
        model: &str,
        automatic: bool,
        now_ms: u64,
    ) -> Result<(), String> {
        if self.blocked {
            return Err(UNREADABLE.to_owned());
        }
        if !valid_input(input_hash) || !valid_model(model) || proposals.len() > MAX_TOPICS {
            return Err(INVALID.to_owned());
        }
        if automatic && self.already_processed(input_hash) {
            return Ok(());
        }

        let mut proposed = BTreeMap::new();
        for proposal in proposals {
            let mut topic = Topic::new(proposal).ok_or_else(|| INVALID.to_owned())?;
            let key = topic_key(&topic.topic);
            if let Some(old) = self.data.topics.get(&key) {
                topic.topic.clone_from(&old.topic);
            }
            if proposed.insert(key, topic).is_some() {
                return Err("기억 정리 결과에 같은 주제가 두 번 있습니다.".to_owned());
            }
        }

        let mut data = self.data.clone();
        let mut changes = BTreeMap::new();
        for (key, topic) in proposed {
            if data.topics.get(&key) == Some(&topic)
                || (automatic && self.data.repeats_reverted_change(&key, &topic))
            {
                continue;
            }
            let before = data.topics.insert(key.clone(), topic.clone());
            changes.insert(
                key,
                Change {
                    before,
                    after: topic,
                },
            );
        }
        if data.topics.len() > MAX_TOPICS {
            return Err(format!(
                "정리한 기억을 {MAX_TOPICS}개까지만 보관할 수 있습니다."
            ));
        }

        data.last_input = input_hash.to_owned();
        data.last_run_ms = now_ms;
        if !changes.is_empty() {
            data.history.insert(
                0,
                Run {
                    id: Uuid::new_v4().to_string(),
                    at_ms: now_ms,
                    input: input_hash.to_owned(),
                    model: model.to_owned(),
                    automatic,
                    reverted: false,
                    changes,
                },
            );
            data.history.truncate(MAX_HISTORY);
        }
        self.commit(data)
    }

    pub(crate) fn revert(&mut self, run_id: &str) -> Result<(), String> {
        if self.blocked {
            return Err(UNREADABLE.to_owned());
        }
        let mut data = self.data.clone();
        let index = data
            .history
            .iter()
            .position(|run| !run.reverted)
            .ok_or_else(|| STALE.to_owned())?;
        let run = &data.history[index];
        if run.id != run_id || !data.matches_after(run) {
            return Err(STALE.to_owned());
        }
        for (key, change) in &run.changes {
            match &change.before {
                Some(topic) => {
                    data.topics.insert(key.clone(), topic.clone());
                }
                None => {
                    data.topics.remove(key);
                }
            }
        }
        data.history[index].reverted = true;
        self.commit(data)
    }

    pub(crate) fn recall_topics(&self) -> impl Iterator<Item = (&str, &str, &[String])> {
        self.data.topics.values().map(|t| (t.topic.as_str(), t.text.as_str(), t.source_ids.as_slice()))
    }

    pub(crate) fn view(&self) -> Value {
        let latest = self
            .data
            .latest_active()
            .filter(|run| self.data.matches_after(run));
        let history: Vec<_> = self
            .data
            .history
            .iter()
            .map(|run| {
                json!({
                    "id": run.id,
                    "at_ms": run.at_ms,
                    "model": run.model,
                    "automatic": run.automatic,
                    "changed": run.changes.len(),
                    "reverted": run.reverted,
                    "can_revert": latest.is_some_and(|active| active.id == run.id),
                })
            })
            .collect();
        json!({
            "automatic": self.automatic(),
            "topics": self.data.topics.values().collect::<Vec<_>>(),
            "history": history,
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
        match write(&self.path, &data) {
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
}

fn single_line(value: &str, max_chars: usize) -> bool {
    value.trim() == value && valid_line(value, max_chars)
}

fn valid_line(value: &str, max_chars: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().take(max_chars + 1).count() <= max_chars
        && !value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn valid_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|uuid| uuid.get_version_num() == 4)
}

fn valid_input(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && ((value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || detect_secret(value).is_none())
}

fn valid_model(value: &str) -> bool {
    single_line(value, MAX_ID_BYTES) && detect_secret(value).is_none()
}

fn topic_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn valid_history(history: &[Run]) -> bool {
    let mut ids = HashSet::new();
    history.iter().all(|run| {
        valid_uuid(&run.id)
            && ids.insert(&run.id)
            && valid_input(&run.input)
            && valid_model(&run.model)
            && (1..=MAX_TOPICS).contains(&run.changes.len())
            && run.changes.iter().all(|(key, change)| {
                change.after.valid()
                    && *key == topic_key(&change.after.topic)
                    && change.before.as_ref().is_none_or(|before| {
                        before.valid()
                            && before.topic == change.after.topic
                            && before != &change.after
                    })
            })
    })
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
    data.valid().then_some(data)
}

pub(crate) fn read_search_topics(
    open: &mut impl FnMut(&str) -> Result<Option<File>, String>,
) -> Result<Vec<Topic>, String> {
    let data = crate::memory::read_search_data(open(FILE_NAME)?, MAX_FILE_BYTES, parse)?;
    Ok(data
        .into_iter()
        .flat_map(|data| data.topics.into_values())
        .collect())
}

fn write(path: &Path, data: &Data) -> Result<(), String> {
    let failed = || SAVE_FAILED.to_owned();
    let bytes = serde_json::to_vec(data).map_err(|_| failed())?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(failed());
    }
    let directory = path.parent().ok_or_else(failed)?;
    fs::create_dir_all(directory).map_err(|_| failed())?;
    let temporary = directory.join(format!("{FILE_NAME}.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| failed())?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if written
        .and_then(|()| replace_file(&temporary, path))
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
        return Err(failed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("dreams-{}", Uuid::new_v4()));
            fs::create_dir_all(path.join("ai")).unwrap();
            Self(path)
        }

        fn load(&self) -> Dreams {
            Dreams::load(&self.0)
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn proposal(topic: &str, text: &str) -> Proposal {
        Proposal {
            topic: topic.to_owned(),
            text: text.to_owned(),
            source_ids: vec!["b".to_owned(), "a".to_owned(), "b".to_owned()],
        }
    }

    #[test]
    fn updates_normalized_topics_and_reverts_latest_change_after_reload() {
        let profile = Profile::new();
        let manual = profile.0.join("ai").join("memory.json");
        let episodic = profile.0.join("ai").join("episodic-memory.json");
        fs::write(&manual, b"manual notes").unwrap();
        fs::write(&episodic, b"episodes").unwrap();
        let mut store = profile.load();
        assert!(!store.automatic());
        store.set_automatic(true).unwrap();
        store
            .apply(
                &[
                    proposal("Database 선택", "SQLite를 사용한다."),
                    proposal("시간대", "서울 시간을 사용한다."),
                ],
                "first",
                "test",
                false,
                10,
            )
            .unwrap();
        let first_id = store.view()["history"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let changed = [proposal(" database  선택 ", "Postgres를 사용한다.")];
        store.apply(&changed, "second", "test", true, 20).unwrap();
        let mut store = profile.load();
        let view = store.view();
        let second_id = view["history"][0]["id"].as_str().unwrap();
        assert!(store.automatic());
        assert_eq!(view["topics"].as_array().unwrap().len(), 2);
        assert_eq!(view["topics"][0]["topic"], "Database 선택");
        assert_eq!(view["topics"][0]["text"], "Postgres를 사용한다.");
        assert_eq!(view["topics"][0]["source_ids"], json!(["a", "b"]));
        assert_eq!(view["history"][0]["changed"], 1);
        assert_eq!(view["history"][0]["can_revert"], true);
        assert_eq!(view["history"][1]["can_revert"], false);
        assert!(store.revert(&first_id).is_err());
        store.apply(&[], "no-change", "test", false, 25).unwrap();
        store.revert(second_id).unwrap();
        let mut store = profile.load();
        let undone = store.view();
        assert_eq!(undone["topics"][0]["text"], "SQLite를 사용한다.");
        assert_eq!(undone["topics"][1]["text"], "서울 시간을 사용한다.");
        assert_eq!(undone["history"][0]["reverted"], true);
        assert_eq!(undone["history"][1]["can_revert"], true);
        assert_eq!(store.last_input(), "no-change");
        assert_eq!(store.last_run_ms(), 25);
        assert!(store.already_processed("second"));
        store.apply(&changed, "second", "test", true, 30).unwrap();
        assert_eq!(store.view(), undone);
        store
            .apply(&changed, "new-input", "test", true, 35)
            .unwrap();
        assert_eq!(store.view(), undone);
        assert_eq!(store.last_input(), "new-input");
        store.revert(&first_id).unwrap();
        assert_eq!(store.view()["topics"], json!([]));

        let unrelated = proposal("회의", "회의는 월요일에 있다.");
        store
            .apply(
                &[changed[0].clone(), unrelated],
                "more-input",
                "test",
                true,
                40,
            )
            .unwrap();
        assert_eq!(store.view()["topics"].as_array().unwrap().len(), 1);
        assert_eq!(store.view()["topics"][0]["topic"], "회의");

        let restored_before_undo = [proposal("Database 선택", "SQLite를 사용한다.")];
        store
            .apply(&restored_before_undo, "different-input", "test", true, 45)
            .unwrap();
        assert_eq!(store.view()["topics"].as_array().unwrap().len(), 1);

        let mut new_evidence = changed.clone();
        new_evidence[0].source_ids = vec!["a".to_owned(), "c".to_owned()];
        store
            .apply(&new_evidence, "new-evidence", "test", true, 50)
            .unwrap();
        assert_eq!(store.view()["topics"][0]["source_ids"], json!(["a", "c"]));
        store.apply(&changed, "second", "test", false, 60).unwrap();
        assert_eq!(store.view()["topics"][0]["source_ids"], json!(["a", "b"]));
        assert_eq!(fs::read(manual).unwrap(), b"manual notes");
        assert_eq!(fs::read(episodic).unwrap(), b"episodes");
    }

    #[test]
    fn rejects_secrets_and_capacity_overflow_as_whole_batches() {
        let profile = Profile::new();
        let mut store = profile.load();
        let invalid = [
            proposal("회의", "회의는 매주 월요일이다."),
            proposal("password:", "dummy-value"),
        ];
        assert!(store.apply(&invalid, "first", "test", false, 10).is_err());
        assert!(!store.path.exists());
        let full: Vec<_> = (0..MAX_TOPICS)
            .map(|index| proposal(&format!("주제 {index}"), "계속 보관한다."))
            .collect();
        store.apply(&full, "full", "test", false, 20).unwrap();
        let baseline = store.view();
        let exceeds_capacity = [
            proposal("주제 0", "문장을 바꾼다."),
            proposal("추가 주제", "한도에 도달했다."),
        ];
        assert!(store
            .apply(&exceeds_capacity, "overflow", "test", false, 30)
            .is_err());
        assert_eq!(store.view(), baseline);
        assert_eq!(profile.load().view(), baseline);
        assert_eq!(store.last_input(), "full");
    }

    #[test]
    fn keeps_recent_change_history_without_displacing_it_with_noops() {
        let profile = Profile::new();
        let mut store = profile.load();
        for index in 0..=MAX_HISTORY {
            let proposals = [proposal(&format!("주제 {index}"), "계속 보관한다.")];
            let input = format!("input-{index}");
            store.apply(&proposals, &input, "test", false, 10).unwrap();
        }
        let last = [proposal(&format!("주제 {MAX_HISTORY}"), "계속 보관한다.")];
        store.apply(&last, "unchanged", "test", false, 20).unwrap();
        let store = profile.load();
        let view = store.view();
        assert_eq!(view["topics"].as_array().unwrap().len(), MAX_HISTORY + 1);
        assert_eq!(view["history"].as_array().unwrap().len(), MAX_HISTORY);
        assert_eq!(store.last_input(), "unchanged");
        assert_eq!(store.last_run_ms(), 20);
    }

    #[test]
    fn unreadable_store_is_preserved() {
        let profile = Profile::new();
        let path = profile.0.join("ai").join(FILE_NAME);
        fs::write(&path, b"{").unwrap();
        let mut store = profile.load();
        assert_eq!(store.view()["error"], UNREADABLE);
        assert!(store.set_automatic(true).is_err());
        assert!(store.apply(&[], "first", "test", false, 10).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }
}
