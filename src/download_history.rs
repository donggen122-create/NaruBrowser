//! Durable download metadata. This store never reads or changes a download payload.
//!
//! Keep one store per history file and native download manager. Start events must
//! be registered in native ID assignment order. Progress can be coalesced by the
//! caller, but persist confirmed state transitions, including confirmed stops.
//! The native adapter must account for WebView2's automatic resume after
//! SERVER_NO_RANGE, FILE_HASH_MISMATCH, and FILE_TOO_SHORT before reporting a
//! terminal interruption. Resumed operations may report fewer bytes than before.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const SCHEMA_VERSION: u32 = 1;
pub const MAX_DOWNLOAD_RECORDS: usize = 2_000;
pub const MAX_ACTIVE_DOWNLOADS: usize = 32;
pub const PROGRESS_COALESCE_MS: u64 = 250;
const MAX_STORE_BYTES: usize = 32 * 1024 * 1024;
const MAX_URL_BYTES: usize = 4_096;
const MAX_ERROR_BYTES: usize = 1_024;
const MAX_QUERY_BYTES: usize = 4_096;
const MAX_FILENAME_UNITS: usize = 120;
const MAX_PATH_UNITS: usize = 240;
const MAX_SAFE_NUMBER: u64 = 9_007_199_254_740_991;
const MAX_NATIVE_BYTES: u64 = i64::MAX as u64;
const RESTART_REASON: &str = "브라우저 재시작으로 다운로드가 중단되었습니다.";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Returns true if progress updates can be coalesced because less than
/// `PROGRESS_COALESCE_MS` (250 ms) has elapsed since the last persisted update.
pub fn should_coalesce_progress(last_persisted_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_persisted_ms) < PROGRESS_COALESCE_MS
}

/// Returns true if the progress should be persisted because at least
/// `PROGRESS_COALESCE_MS` (250 ms) has elapsed or `force_flush` is true.
pub fn should_persist_progress(last_persisted_ms: u64, now_ms: u64, force_flush: bool) -> bool {
    force_flush || now_ms.saturating_sub(last_persisted_ms) >= PROGRESS_COALESCE_MS
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Receiving,
    Paused,
    Completed,
    Cancelled,
    Interrupted,
    /// The native manager retains the operation for this run.
    InterruptedResumable,
}

impl DownloadState {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Receiving | Self::Paused | Self::InterruptedResumable
        )
    }
}

// URLs (including their queries) and paths are local user data. Deliberately do
// not derive Debug for types carrying them.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadSnapshot {
    /// Valid HTTP(S) URL without credentials, when available and retained.
    pub url: Option<String>,
    pub filename: String,
    /// Absent for failed/cancelled starts that never reserved a destination.
    pub path: Option<String>,
    pub state: DownloadState,
    pub received: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadRecord {
    #[serde(with = "uuid_text")]
    pub record_id: Uuid,
    #[serde(with = "uuid_text")]
    pub run_id: Uuid,
    pub native_id: u64,
    pub started_at_ms: u64,
    /// Time of the last persisted change to this record.
    pub updated_at_ms: u64,
    #[serde(deserialize_with = "deserialize_object")]
    pub snapshot: DownloadSnapshot,
}

#[derive(Default)]
pub struct DownloadFilter<'a> {
    pub record_id: Option<Uuid>,
    pub state: Option<DownloadState>,
    /// Case-insensitive filename or URL substring.
    pub query: Option<&'a str>,
    /// Inclusive Unix time bounds on the start of the transfer.
    pub started_after_ms: Option<u64>,
    pub started_before_ms: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredHistory {
    version: u32,
    #[serde(deserialize_with = "deserialize_records")]
    records: Vec<DownloadRecord>,
}

pub struct DownloadHistory {
    path: PathBuf,
    run_id: Uuid,
    last_native_id: u64,
    history: StoredHistory,
    // Only retained live transfers in this run can have an unchanged event
    // newer than the last durable change. Bounded by the history record cap.
    latest_unchanged_at_ms: HashMap<u64, u64>,
}

impl DownloadHistory {
    /// Load and validate all data before writing. If recovery fails, the last
    /// file is preserved and this call does not return a writable store.
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut history = read_history(path)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(MAX_SAFE_NUMBER as u128) as u64;
        let mut recovered = false;
        for record in &mut history.records {
            if record.snapshot.state.is_active() {
                record.snapshot.state = DownloadState::Interrupted;
                record.snapshot.error = Some(RESTART_REASON.into());
                record.updated_at_ms = record.updated_at_ms.max(now);
                recovered = true;
            }
        }
        if recovered {
            write_history(path, &history)?;
        }
        let run_id = loop {
            let candidate = Uuid::new_v4();
            if !history
                .records
                .iter()
                .any(|record| record.run_id == candidate)
            {
                break candidate;
            }
        };
        Ok(Self {
            path: path.into(),
            run_id,
            last_native_id: 0,
            history,
            latest_unchanged_at_ms: HashMap::new(),
        })
    }

    pub fn run_id(&self) -> Uuid {
        self.run_id
    }

    /// Number of downloads currently in an active state (Receiving, Paused, InterruptedResumable).
    pub fn active_downloads_count(&self) -> usize {
        self.history
            .records
            .iter()
            .filter(|record| record.snapshot.state.is_active())
            .count()
    }

    /// Returns true if the active downloads count reaches or exceeds `MAX_ACTIVE_DOWNLOADS` (32).
    pub fn is_at_active_capacity(&self) -> bool {
        self.active_downloads_count() >= MAX_ACTIVE_DOWNLOADS
    }

    /// Register an ID in allocation order. A duplicate of the current snapshot
    /// returns the existing UUID; a conflicting duplicate is an error. An ID
    /// already passed and no longer retained returns None and stays hidden.
    /// Pass Unix time in milliseconds.
    pub fn record_start(
        &mut self,
        native_id: u64,
        mut snapshot: DownloadSnapshot,
        at_ms: u64,
    ) -> Result<Option<Uuid>, String> {
        validate_native_id(native_id)?;
        validate_timestamp(at_ms)?;
        if let Some(index) = self.current_index(native_id) {
            snapshot.bound_error();
            let existing = &self.history.records[index];
            return if existing.snapshot == snapshot {
                Ok(Some(existing.record_id))
            } else {
                Err("이미 등록한 다운로드 ID의 시작 정보가 다릅니다.".into())
            };
        }
        if native_id <= self.last_native_id {
            return Ok(None);
        }
        snapshot.bound_error();
        snapshot.validate()?;

        let record_id = loop {
            let candidate = Uuid::new_v4();
            if !self
                .history
                .records
                .iter()
                .any(|record| record.record_id == candidate)
            {
                break candidate;
            }
        };
        let mut next = self.history.clone();
        if next.records.len() == MAX_DOWNLOAD_RECORDS {
            let oldest_terminal = next
                .records
                .iter()
                .enumerate()
                .filter(|(_, record)| !record.snapshot.state.is_active())
                .min_by_key(|(_, record)| record.started_at_ms)
                .map(|(index, _)| index)
                .ok_or_else(|| "진행 중인 다운로드가 이력 개수 상한에 도달했습니다.".to_string())?;
            next.records.remove(oldest_terminal);
        }
        next.records.push(DownloadRecord {
            record_id,
            run_id: self.run_id,
            native_id,
            started_at_ms: at_ms,
            updated_at_ms: at_ms,
            snapshot,
        });
        self.commit(next)?;
        self.last_native_id = native_id;
        Ok(Some(record_id))
    }

    /// Update a retained transfer in this run. Returns true when the record was
    /// changed on disk. Unchanged observations still count for event ordering.
    /// Supply terminal snapshots once the native operation has confirmed the
    /// final state. Pass the observation's Unix time in milliseconds.
    pub fn update(
        &mut self,
        native_id: u64,
        mut snapshot: DownloadSnapshot,
        at_ms: u64,
    ) -> Result<bool, String> {
        validate_native_id(native_id)?;
        let Some(index) = self.current_index(native_id) else {
            return Ok(false);
        };
        let existing = &self.history.records[index];
        let last_observed_at_ms = self
            .latest_unchanged_at_ms
            .get(&native_id)
            .copied()
            .unwrap_or(existing.updated_at_ms);
        if !existing.snapshot.state.is_active() || at_ms < last_observed_at_ms {
            return Ok(false);
        }
        validate_timestamp(at_ms)?;
        snapshot.bound_error();
        if existing.snapshot == snapshot {
            if at_ms > existing.updated_at_ms {
                self.latest_unchanged_at_ms.insert(native_id, at_ms);
            }
            return Ok(false);
        }
        snapshot.validate()?;
        if existing.snapshot.url != snapshot.url
            || existing.snapshot.filename != snapshot.filename
            || existing.snapshot.path != snapshot.path
        {
            return Err("다운로드 이력의 주소, 파일 이름, 저장 경로는 바꿀 수 없습니다.".into());
        }
        let mut next = self.history.clone();
        next.records[index].snapshot = snapshot;
        next.records[index].updated_at_ms = at_ms;
        self.commit(next)?;
        self.latest_unchanged_at_ms.remove(&native_id);
        Ok(true)
    }

    pub fn search(&self, filter: &DownloadFilter<'_>) -> Result<Vec<&DownloadRecord>, String> {
        let query = filter.normalized_query()?;
        let mut result: Vec<_> = self
            .history
            .records
            .iter()
            .rev()
            .filter(|record| filter.matches(record, query.as_deref()))
            .collect();
        result.sort_by_key(|record| Reverse(record.started_at_ms));
        Ok(result)
    }

    /// Remove matching records. The only filesystem write is to the history
    /// store; download paths are never passed to filesystem APIs.
    pub fn clear(&mut self, filter: &DownloadFilter<'_>) -> Result<usize, String> {
        let query = filter.normalized_query()?;
        let mut next = self.history.clone();
        let mut cleared_native_ids = Vec::new();
        next.records.retain(|record| {
            let matches = filter.matches(record, query.as_deref());
            if matches && record.run_id == self.run_id {
                cleared_native_ids.push(record.native_id);
            }
            !matches
        });
        let removed = self.history.records.len() - next.records.len();
        if removed > 0 {
            self.commit(next)?;
            for native_id in cleared_native_ids {
                self.latest_unchanged_at_ms.remove(&native_id);
            }
        }
        Ok(removed)
    }

    fn current_index(&self, native_id: u64) -> Option<usize> {
        self.history
            .records
            .iter()
            .rposition(|record| record.run_id == self.run_id && record.native_id == native_id)
    }

    fn commit(&mut self, next: StoredHistory) -> Result<(), String> {
        write_history(&self.path, &next)?;
        self.history = next;
        Ok(())
    }
}

impl DownloadFilter<'_> {
    fn normalized_query(&self) -> Result<Option<String>, String> {
        if let Some(after) = self.started_after_ms {
            validate_timestamp(after)?;
        }
        if let Some(before) = self.started_before_ms {
            validate_timestamp(before)?;
        }
        if matches!((self.started_after_ms, self.started_before_ms), (Some(a), Some(b)) if a > b) {
            return Err("다운로드 이력 검색의 시간 범위가 올바르지 않습니다.".into());
        }
        if self
            .query
            .is_some_and(|query| query.len() > MAX_QUERY_BYTES)
        {
            return Err("다운로드 이력 검색어가 너무 깁니다.".into());
        }
        Ok(self
            .query
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .map(str::to_lowercase))
    }

    fn matches(&self, record: &DownloadRecord, query: Option<&str>) -> bool {
        self.record_id.is_none_or(|id| record.record_id == id)
            && self
                .state
                .is_none_or(|state| record.snapshot.state == state)
            && self
                .started_after_ms
                .is_none_or(|after| record.started_at_ms >= after)
            && self
                .started_before_ms
                .is_none_or(|before| record.started_at_ms <= before)
            && query.is_none_or(|query| {
                record.snapshot.filename.to_lowercase().contains(query)
                    || record
                        .snapshot
                        .url
                        .as_deref()
                        .is_some_and(|url| url.to_lowercase().contains(query))
            })
    }
}

impl DownloadSnapshot {
    /// Helper for a Save-As cancellation where the user closed the file dialog
    /// before any path was selected or bytes were transferred.
    pub fn save_as_cancelled(filename: String, url: Option<String>) -> Self {
        Self {
            url,
            filename,
            path: None,
            state: DownloadState::Cancelled,
            received: 0,
            total: None,
            error: None,
        }
    }

    /// Helper for a download start failure before reserving a target path.
    pub fn start_failed(filename: String, url: Option<String>, reason: String) -> Self {
        Self {
            url,
            filename,
            path: None,
            state: DownloadState::Interrupted,
            received: 0,
            total: None,
            error: Some(reason),
        }
    }

    fn bound_error(&mut self) {
        if let Some(error) = self.error.as_mut() {
            let mut end = error.len().min(MAX_ERROR_BYTES);
            while !error.is_char_boundary(end) {
                end -= 1;
            }
            error.truncate(end);
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.filename.len() > MAX_FILENAME_UNITS * 3
            || self.filename.encode_utf16().count() > MAX_FILENAME_UNITS
            || !valid_component(&self.filename)
            || self
                .filename
                .chars()
                .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return Err("다운로드 이력의 파일 이름이 올바르지 않습니다.".into());
        }
        if self.url.as_deref().is_some_and(|value| !valid_url(value)) {
            return Err("다운로드 이력의 웹 주소가 올바르지 않습니다.".into());
        }
        if let Some(path) = self.path.as_deref() {
            if !valid_path(path, &self.filename) {
                return Err("다운로드 이력의 저장 경로가 올바르지 않습니다.".into());
            }
        } else if self.state.is_active()
            || self.state == DownloadState::Completed
            || self.received != 0
            || self.total.is_some()
        {
            return Err("다운로드 이력에 저장 경로가 없습니다.".into());
        }
        if self.received > MAX_NATIVE_BYTES
            || self.total.is_some_and(|total| {
                total > MAX_NATIVE_BYTES
                    || total < self.received
                    || (self.state == DownloadState::Completed && total != self.received)
            })
        {
            return Err("다운로드 이력의 전송 바이트 수가 올바르지 않습니다.".into());
        }
        if self.error.as_ref().is_some_and(|error| {
            error.len() > MAX_ERROR_BYTES
                || error.contains('\0')
                || self.state == DownloadState::Completed
        }) {
            return Err("다운로드 이력의 오류 정보가 올바르지 않습니다.".into());
        }
        Ok(())
    }
}

fn validate_native_id(id: u64) -> Result<(), String> {
    if !(1..=MAX_SAFE_NUMBER).contains(&id) {
        return Err("다운로드 이력의 전송 ID가 올바르지 않습니다.".into());
    }
    Ok(())
}

fn validate_timestamp(at_ms: u64) -> Result<(), String> {
    if at_ms > MAX_SAFE_NUMBER {
        return Err("다운로드 이력의 시간이 올바르지 않습니다.".into());
    }
    Ok(())
}

fn valid_url(value: &str) -> bool {
    if value.len() > MAX_URL_BYTES || value.trim() != value || value.chars().any(char::is_control) {
        return false;
    }
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

// Lexical validation only. DownloadManager produces conventional absolute drive
// or UNC paths. Never resolve a historical path or probe it on disk.
fn valid_path(path: &str, filename: &str) -> bool {
    if path.len() > MAX_PATH_UNITS * 3 || path.encode_utf16().count() > MAX_PATH_UNITS {
        return false;
    }
    let bytes = path.as_bytes();
    let is_sep = |c| matches!(c, b'/' | b'\\');
    let (parts, minimum) = match bytes {
        [drive, b':', sep, ..] if drive.is_ascii_alphabetic() && is_sep(*sep) => (&path[3..], 1),
        [first, second, ..] if is_sep(*first) && is_sep(*second) => (&path[2..], 3),
        _ => return false,
    };
    let mut count = 0;
    let mut last = "";
    for part in parts.split(['/', '\\']) {
        if !valid_component(part) {
            return false;
        }
        count += 1;
        last = part;
    }
    count >= minimum && last == filename
}

fn valid_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    !numbered_device
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        )
}

// Serde's derived struct visitor also accepts positional arrays. Require a map
// first, then forward it to the derived visitor so duplicate keys are rejected.
fn deserialize_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ObjectVisitor<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a download history JSON object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(ObjectVisitor::<T>(PhantomData))
}

struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_object(deserializer).map(Self)
    }
}

fn deserialize_records<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<DownloadRecord>, D::Error> {
    struct RecordsVisitor;
    impl<'de> serde::de::Visitor<'de> for RecordsVisitor {
        type Value = Vec<DownloadRecord>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "at most {MAX_DOWNLOAD_RECORDS} download records")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut records = Vec::new();
            while let Some(JsonObject(record)) = seq.next_element::<JsonObject<DownloadRecord>>()? {
                if records.len() == MAX_DOWNLOAD_RECORDS {
                    return Err(serde::de::Error::custom("too many download records"));
                }
                records.push(record);
            }
            Ok(records)
        }
    }
    deserializer.deserialize_seq(RecordsVisitor)
}

mod uuid_text {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::{Uuid, Variant};

    pub fn serialize<S: Serializer>(id: &Uuid, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&id.hyphenated())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
        let text = String::deserialize(deserializer)?;
        Uuid::parse_str(&text)
            .ok()
            .filter(|id| {
                id.get_version_num() == 4
                    && id.get_variant() == Variant::RFC4122
                    && id.hyphenated().to_string() == text
            })
            .ok_or_else(|| serde::de::Error::custom("invalid download UUID"))
    }
}

fn read_history(path: &Path) -> Result<StoredHistory, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(StoredHistory {
                version: SCHEMA_VERSION,
                records: Vec::new(),
            });
        }
        Err(error) => return Err(format!("다운로드 이력을 열지 못했습니다: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("다운로드 이력 파일을 확인하지 못했습니다: {error}"))?;
    if !metadata.is_file() || metadata.len() > MAX_STORE_BYTES as u64 {
        return Err(
            "다운로드 이력 파일 형식 또는 크기 상한이 올바르지 않습니다. 원본을 보존합니다.".into(),
        );
    }
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("다운로드 이력을 읽지 못했습니다: {error}"))?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err("다운로드 이력 파일이 크기 상한을 넘습니다. 원본을 보존합니다.".into());
    }
    // A deserializer error can include the actual invalid value. Report only
    // its position so we do not expose URL or path contents in caller logs.
    let JsonObject(history): JsonObject<StoredHistory> =
        serde_json::from_slice(&bytes).map_err(|error| {
            format!(
                "다운로드 이력 형식이 손상되었습니다 ({}:{}). 원본을 보존합니다.",
                error.line(),
                error.column()
            )
        })?;
    validate_history(&history).map_err(|error| format!("{error} 원본을 보존합니다."))?;
    Ok(history)
}

fn validate_history(history: &StoredHistory) -> Result<(), String> {
    if history.version != SCHEMA_VERSION {
        return Err("지원하지 않는 다운로드 이력 버전입니다.".into());
    }
    let mut records = HashSet::new();
    let mut transfers = HashSet::new();
    for record in &history.records {
        if !records.insert(record.record_id) || !transfers.insert((record.run_id, record.native_id))
        {
            return Err("다운로드 이력에 중복된 ID가 있습니다.".into());
        }
        validate_native_id(record.native_id)?;
        validate_timestamp(record.started_at_ms)?;
        validate_timestamp(record.updated_at_ms)?;
        if record.updated_at_ms < record.started_at_ms {
            return Err("다운로드 이력의 시작과 수정 시간이 올바르지 않습니다.".into());
        }
        record.snapshot.validate()?;
    }
    Ok(())
}

// This follows storage.rs: serialize into a bounded buffer, sync a uniquely
// named sibling, then atomically replace the destination. Its helpers are
// private; share them when the history module is wired into the host.
fn write_history(path: &Path, history: &StoredHistory) -> Result<(), String> {
    let mut buffer = BoundedBuffer(Vec::new());
    serde_json::to_writer(&mut buffer, history).map_err(|_| {
        "다운로드 이력을 직렬화하지 못했거나 크기 상한을 넘습니다. 이전 파일을 보존합니다."
            .to_string()
    })?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("다운로드 이력 폴더를 만들지 못했습니다: {error}"))?;
    }
    let (temporary, mut file) = create_temporary(path)
        .map_err(|error| format!("임시 다운로드 이력 파일을 만들지 못했습니다: {error}"))?;
    let written = file.write_all(&buffer.0).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|_| replace_file(&temporary, path)) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "다운로드 이력을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}"
        ));
    }
    Ok(())
}

struct BoundedBuffer(Vec<u8>);

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_STORE_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "download history is too large",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn create_temporary(target: &Path) -> io::Result<(PathBuf, File)> {
    let name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "download history filename is missing",
        )
    })?;
    for _ in 0..16 {
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(
            ".tmp-{}-{}-{}",
            std::process::id(),
            Uuid::new_v4(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = target.with_file_name(temporary_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no unique temporary download history filename",
    ))
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "download history path contains NUL",
        ));
    }
    // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH; both files are siblings.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("naru-download-history-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn history_path(&self) -> PathBuf {
            self.0.join("download-history.json")
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            // Only this test's uniquely created fixture directory is cleaned up.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn snapshot(filename: &str, state: DownloadState) -> DownloadSnapshot {
        DownloadSnapshot {
            filename: filename.into(),
            url: Some(format!("https://example.test/downloads/{filename}")),
            path: Some(format!(r"C:\Users\Test\Downloads\{filename}")),
            state,
            received: if state == DownloadState::Completed {
                8
            } else {
                2
            },
            total: Some(8),
            error: None,
        }
    }

    fn record(history: &DownloadHistory, id: Uuid) -> &DownloadRecord {
        history
            .search(&DownloadFilter {
                record_id: Some(id),
                ..Default::default()
            })
            .unwrap()[0]
    }

    #[test]
    fn updates_keep_identity_and_ignore_stale_or_post_terminal_progress() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        assert!(!path.exists());
        let active = snapshot("파일.txt", DownloadState::Receiving);
        let id = history
            .record_start(1, active.clone(), 10)
            .unwrap()
            .unwrap();
        assert_eq!(
            history.record_start(1, active.clone(), 10).unwrap(),
            Some(id)
        );
        assert!(history
            .record_start(1, snapshot("different.txt", DownloadState::Receiving), 10)
            .is_err());
        let mut paused = active.clone();
        paused.state = DownloadState::Paused;
        paused.received = 4;
        assert!(history.update(1, paused, 20).unwrap());
        assert!(!history.update(1, active.clone(), 19).unwrap());
        let mut wrong = snapshot("different.txt", DownloadState::Receiving);
        wrong.received = 5;
        assert!(history.update(1, wrong, 21).is_err());
        let mut interrupted = active.clone();
        interrupted.state = DownloadState::InterruptedResumable;
        interrupted.received = 4;
        assert!(history.update(1, interrupted, 22).unwrap());
        let mut resumed = active.clone();
        resumed.received = 0;
        assert!(history.update(1, resumed, 23).unwrap());
        assert_eq!(record(&history, id).snapshot.received, 0);
        assert!(history
            .update(1, snapshot("파일.txt", DownloadState::Completed), 30)
            .unwrap());
        let original = fs::read(&path).unwrap();
        assert!(!history.update(1, active, 40).unwrap());
        assert_eq!(fs::read(&path).unwrap(), original);
        let saved = record(&history, id);
        assert_eq!(saved.run_id, history.run_id());
        assert_eq!(saved.native_id, 1);
        assert_eq!((saved.started_at_ms, saved.updated_at_ms), (10, 30));
        assert_eq!(saved.snapshot.state, DownloadState::Completed);
        assert_eq!(saved.snapshot.received, 8);
    }

    #[test]
    fn unchanged_observation_orders_events_without_touching_the_store() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        let receiving = snapshot("active.txt", DownloadState::Receiving);
        let id = history
            .record_start(1, receiving.clone(), 10)
            .unwrap()
            .unwrap();
        let original = fs::read(&path).unwrap();
        let blocked = dir.0.join("blocked");
        fs::create_dir(&blocked).unwrap();
        history.path = blocked;
        assert!(!history.update(1, receiving.clone(), 30).unwrap());
        let completed = snapshot("active.txt", DownloadState::Completed);
        assert!(history.update(1, completed.clone(), 40).is_err());
        assert!(history.clear(&DownloadFilter::default()).is_err());
        assert!(!history.update(1, completed.clone(), 20).unwrap());
        assert_eq!(record(&history, id).updated_at_ms, 10);
        assert_eq!(
            record(&history, id).snapshot.state,
            DownloadState::Receiving
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        history.path = path;
        assert!(history.update(1, completed, 35).unwrap());
        assert_eq!(record(&history, id).updated_at_ms, 35);
        assert!(history.latest_unchanged_at_ms.is_empty());

        history.record_start(2, receiving.clone(), 50).unwrap();
        assert!(!history.update(2, receiving, 60).unwrap());
        assert_eq!(history.latest_unchanged_at_ms.len(), 1);
        assert_eq!(history.clear(&DownloadFilter::default()).unwrap(), 2);
        assert!(history.latest_unchanged_at_ms.is_empty());
    }

    #[test]
    fn stores_pathless_failed_starts_and_unknown_total_without_inventing_metadata() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        let failed = DownloadSnapshot {
            url: None,
            filename: "download".into(),
            path: None,
            state: DownloadState::Interrupted,
            received: 0,
            total: None,
            error: Some("주소를 읽지 못했습니다.".into()),
        };
        let failed_id = history.record_start(1, failed.clone(), 1).unwrap().unwrap();
        let mut unlisted_url = snapshot("payload.txt", DownloadState::Completed);
        unlisted_url.url = None;
        unlisted_url.total = None;
        let done_id = history
            .record_start(2, unlisted_url.clone(), 2)
            .unwrap()
            .unwrap();
        let reopened = DownloadHistory::open(&path).unwrap();
        assert!(record(&reopened, failed_id).snapshot == failed);
        assert!(record(&reopened, done_id).snapshot == unlisted_url);
    }

    #[test]
    fn restart_interrupts_active_records_without_reusing_identity_or_changing_terminal_records() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let (old_run, live_ids, terminals) = {
            let mut history = DownloadHistory::open(&path).unwrap();
            let active = history
                .record_start(1, snapshot("receiving.txt", DownloadState::Receiving), 10)
                .unwrap()
                .unwrap();
            let paused = history
                .record_start(2, snapshot("paused.txt", DownloadState::Paused), 20)
                .unwrap()
                .unwrap();
            let resumable = history
                .record_start(
                    3,
                    snapshot("resumable.txt", DownloadState::InterruptedResumable),
                    25,
                )
                .unwrap()
                .unwrap();
            let mut terminals = Vec::new();
            for (id, state) in [
                (4, DownloadState::Completed),
                (5, DownloadState::Cancelled),
                (6, DownloadState::Interrupted),
            ] {
                let mut terminal = snapshot("terminal.txt", state);
                if state != DownloadState::Completed {
                    terminal.error = Some("원래 오류".into());
                }
                let id = history.record_start(id, terminal, 30).unwrap().unwrap();
                terminals.push(record(&history, id).clone());
            }
            (history.run_id(), [active, paused, resumable], terminals)
        };
        let mut history = DownloadHistory::open(&path).unwrap();
        assert_ne!(history.run_id(), old_run);
        for id in live_ids {
            let item = record(&history, id);
            assert_eq!(item.run_id, old_run);
            assert_eq!(item.snapshot.state, DownloadState::Interrupted);
            assert_eq!(item.snapshot.error.as_deref(), Some(RESTART_REASON));
            assert_eq!(item.snapshot.received, 2);
            assert!(item.updated_at_ms >= item.started_at_ms);
        }
        for terminal in terminals {
            assert!(record(&history, terminal.record_id) == &terminal);
        }
        let recovered = fs::read(&path).unwrap();
        let persisted = read_history(&path).unwrap();
        for item in &persisted.records[..live_ids.len()] {
            assert_eq!(item.snapshot.state, DownloadState::Interrupted);
        }
        assert!(!history
            .update(1, snapshot("receiving.txt", DownloadState::Completed), 40)
            .unwrap());
        assert_eq!(fs::read(&path).unwrap(), recovered);
        let replacement = history
            .record_start(1, snapshot("new.txt", DownloadState::Receiving), 50)
            .unwrap()
            .unwrap();
        assert_ne!(live_ids[0], replacement);
        assert_eq!(
            record(&history, live_ids[0]).snapshot.state,
            DownloadState::Interrupted
        );
        assert_eq!(record(&history, replacement).run_id, history.run_id());
    }

    #[test]
    fn filters_match_filename_or_url_and_clear_does_not_resurrect_transfers() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        let active = snapshot("Report-서울.txt", DownloadState::Receiving);
        let id = history
            .record_start(1, active.clone(), 10)
            .unwrap()
            .unwrap();
        let mut done = snapshot("data.txt", DownloadState::Completed);
        done.url = Some("https://example.test/REPORT".into());
        let done_id = history.record_start(2, done, 20).unwrap().unwrap();
        let filter = DownloadFilter {
            query: Some("  rEpOrT "),
            ..Default::default()
        };
        let ids: Vec<_> = history
            .search(&filter)
            .unwrap()
            .into_iter()
            .map(|record| record.record_id)
            .collect();
        assert_eq!(ids, [done_id, id]);
        let selection = DownloadFilter {
            state: Some(DownloadState::Receiving),
            started_after_ms: Some(10),
            started_before_ms: Some(10),
            ..filter
        };
        assert_eq!(history.clear(&selection).unwrap(), 1);
        assert!(!history.update(1, active.clone(), 30).unwrap());
        assert_eq!(history.record_start(1, active, 30).unwrap(), None);
        assert_eq!(history.search(&selection).unwrap().len(), 0);
        let reopened = DownloadHistory::open(&path).unwrap();
        assert_eq!(
            reopened.search(&DownloadFilter::default()).unwrap().len(),
            1
        );
        assert_eq!(
            record(&reopened, done_id).snapshot.state,
            DownloadState::Completed
        );
    }

    #[cfg(windows)]
    #[test]
    fn clearing_a_record_leaves_the_download_payload_unchanged() {
        let dir = TestDirectory::new();
        let payload = dir.0.join("file.txt");
        let original = b"downloaded bytes";
        fs::write(&payload, original).unwrap();
        let mut item = snapshot("file.txt", DownloadState::Completed);
        item.path = Some(payload.to_str().unwrap().into());
        let mut history = DownloadHistory::open(&dir.history_path()).unwrap();
        history.record_start(1, item, 1).unwrap();
        assert_eq!(history.clear(&DownloadFilter::default()).unwrap(), 1);
        assert_eq!(fs::read(payload).unwrap(), original);
    }

    #[test]
    fn corrupt_or_unsupported_history_is_rejected_without_rewrite() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let active = {
            let mut history = DownloadHistory::open(&path).unwrap();
            history
                .record_start(1, snapshot("active.txt", DownloadState::Receiving), 10)
                .unwrap();
            serde_json::to_value(&history.history).unwrap()
        };
        let row = &active["records"][0];
        let mut bad = vec![b"{ invalid JSON".to_vec(), vec![0xff]];
        for (field, value) in [
            ("state", serde_json::json!("unknown")),
            ("path", serde_json::json!(r"C:\Downloads\..\active.txt")),
            ("path", serde_json::json!(r"C:\Downloads\else.txt")),
            ("path", serde_json::json!(r"\\?\C:\Downloads\active.txt")),
            ("received", serde_json::json!(9)),
            ("total", serde_json::json!(-1)),
            ("url", serde_json::json!("https://secret@example.test/")),
        ] {
            let mut invalid = active.clone();
            let mut second = row.clone();
            second["recordId"] = serde_json::json!(Uuid::new_v4().to_string());
            second["nativeId"] = serde_json::json!(2);
            second["snapshot"][field] = value;
            invalid["records"].as_array_mut().unwrap().push(second);
            bad.push(serde_json::to_vec(&invalid).unwrap());
        }
        for (field, value) in [
            ("version", serde_json::json!(2)),
            ("unknown", serde_json::json!(true)),
        ] {
            let mut invalid = active.clone();
            invalid[field] = value;
            bad.push(serde_json::to_vec(&invalid).unwrap());
        }
        for (field, value) in [
            ("recordId", serde_json::json!("not-a-uuid")),
            ("updatedAtMs", serde_json::json!(9)),
        ] {
            let mut invalid = active.clone();
            invalid["records"][0][field] = value;
            bad.push(serde_json::to_vec(&invalid).unwrap());
        }
        for distinct_record_id in [false, true] {
            let mut invalid = active.clone();
            let mut duplicate = row.clone();
            if distinct_record_id {
                duplicate["recordId"] = serde_json::json!(Uuid::new_v4().to_string());
            } else {
                duplicate["nativeId"] = serde_json::json!(2);
            }
            invalid["records"].as_array_mut().unwrap().push(duplicate);
            bad.push(serde_json::to_vec(&invalid).unwrap());
        }
        for original in bad {
            fs::write(&path, &original).unwrap();
            assert!(DownloadHistory::open(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        let oversized = File::create(&path).unwrap();
        oversized.set_len(MAX_STORE_BYTES as u64 + 1).unwrap();
        drop(oversized);
        assert!(DownloadHistory::open(&path).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            MAX_STORE_BYTES as u64 + 1
        );
    }

    #[test]
    fn positional_arrays_are_rejected_at_each_object_level() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        history
            .record_start(1, snapshot("active.txt", DownloadState::Receiving), 10)
            .unwrap();
        let valid = serde_json::to_value(&history.history).unwrap();
        let record = &valid["records"][0];
        let snapshot = &record["snapshot"];

        let root_array = serde_json::json!([valid["version"], valid["records"]]);
        let mut record_array = valid.clone();
        record_array["records"][0] = serde_json::json!([
            record["recordId"],
            record["runId"],
            record["nativeId"],
            record["startedAtMs"],
            record["updatedAtMs"],
            snapshot,
        ]);
        let mut snapshot_array = valid.clone();
        snapshot_array["records"][0]["snapshot"] = serde_json::json!([
            snapshot["url"],
            snapshot["filename"],
            snapshot["path"],
            snapshot["state"],
            snapshot["received"],
            snapshot["total"],
            snapshot["error"],
        ]);

        for invalid in [root_array, record_array, snapshot_array] {
            let original = serde_json::to_vec(&invalid).unwrap();
            fs::write(&path, &original).unwrap();
            assert!(DownloadHistory::open(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn truncation_respects_utf8_and_retention_prefers_old_terminal_records() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        let mut active = snapshot("active.txt", DownloadState::InterruptedResumable);
        active.error = Some(format!("{}한글", "x".repeat(MAX_ERROR_BYTES - 1)));
        let id = history.record_start(1, active, 0).unwrap().unwrap();
        assert_eq!(
            record(&history, id)
                .snapshot
                .error
                .as_deref()
                .unwrap()
                .len(),
            MAX_ERROR_BYTES - 1
        );
        let old = Uuid::new_v4();
        for index in 1..MAX_DOWNLOAD_RECORDS {
            history.history.records.push(DownloadRecord {
                record_id: if index == 1 { old } else { Uuid::new_v4() },
                run_id: history.run_id,
                native_id: index as u64 + 1,
                started_at_ms: index as u64,
                updated_at_ms: index as u64,
                snapshot: snapshot("old.txt", DownloadState::Completed),
            });
        }
        history.last_native_id = MAX_DOWNLOAD_RECORDS as u64;
        history
            .record_start(
                MAX_DOWNLOAD_RECORDS as u64 + 1,
                snapshot("new.txt", DownloadState::Receiving),
                10_000,
            )
            .unwrap();
        assert_eq!(
            read_history(&path).unwrap().records.len(),
            MAX_DOWNLOAD_RECORDS
        );
        assert_eq!(
            record(&history, id).snapshot.state,
            DownloadState::InterruptedResumable
        );
        assert!(history
            .search(&DownloadFilter {
                record_id: Some(old),
                ..Default::default()
            })
            .unwrap()
            .is_empty());
        let mut over_count = serde_json::to_value(&history.history).unwrap();
        let rows = over_count["records"].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        let original = serde_json::to_vec(&over_count).unwrap();
        fs::write(&path, &original).unwrap();
        assert!(DownloadHistory::open(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn failed_replacement_does_not_commit_updates_or_consume_native_ids() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        let active = snapshot("active.txt", DownloadState::Receiving);
        let id = history.record_start(1, active.clone(), 1).unwrap().unwrap();
        let original = fs::read(&path).unwrap();
        let blocked = dir.0.join("blocked");
        fs::create_dir(&blocked).unwrap();
        let marker = blocked.join("keep");
        fs::write(&marker, b"keep").unwrap();
        history.path = blocked;
        assert!(history
            .update(1, snapshot("active.txt", DownloadState::Completed), 2)
            .is_err());
        assert!(history.clear(&DownloadFilter::default()).is_err());
        assert!(history.record_start(2, active.clone(), 2).is_err());
        assert_eq!(
            record(&history, id).snapshot.state,
            DownloadState::Receiving
        );
        assert_eq!(history.search(&DownloadFilter::default()).unwrap().len(), 1);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(marker).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        history.path = path;
        assert!(history.record_start(2, active, 2).unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    fn recovery_failure_preserves_read_only_history() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();
        history
            .record_start(1, snapshot("active.txt", DownloadState::Receiving), 1)
            .unwrap();
        drop(history);
        let original = fs::read(&path).unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let result = DownloadHistory::open(&path);
        fs::set_permissions(&path, original_permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    /// BC-S3-01: 32 active slots limit & progress coalescing helper tests.
    #[test]
    fn bc_s3_01_active_32_slot_limit_and_coalesce_helpers() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();

        // Verify coalescing helpers
        assert!(should_coalesce_progress(1000, 1249));
        assert!(!should_coalesce_progress(1000, 1250));
        assert!(!should_persist_progress(1000, 1249, false));
        assert!(should_persist_progress(1000, 1249, true)); // force_flush
        assert!(should_persist_progress(1000, 1250, false));

        // Fill up to 32 active slots
        for i in 1..=MAX_ACTIVE_DOWNLOADS as u64 {
            let snap = snapshot(&format!("active_{i}.bin"), DownloadState::Receiving);
            assert!(history.record_start(i, snap, i * 10).unwrap().is_some());
        }
        assert_eq!(history.active_downloads_count(), 32);
        assert!(history.is_at_active_capacity());

        // Test Save-As Cancelled helper (path is None)
        let cancelled = DownloadSnapshot::save_as_cancelled(
            "cancel.zip".into(),
            Some("https://example.com/cancel.zip".into()),
        );
        let cancel_id = history.record_start(33, cancelled, 500).unwrap();
        assert!(cancel_id.is_some());
        assert_eq!(history.active_downloads_count(), 32); // Cancelled is not active

        // Test Start Failed helper (path is None)
        let failed = DownloadSnapshot::start_failed(
            "failed.zip".into(),
            Some("https://example.com/failed.zip".into()),
            "Access denied before open".into(),
        );
        let fail_id = history.record_start(34, failed, 600).unwrap();
        assert!(fail_id.is_some());
    }

    /// BC-S3-01: FIFO eviction of oldest terminal record at MAX_DOWNLOAD_RECORDS (2,000).
    #[test]
    fn bc_s3_01_fifo_eviction_at_2000_records() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();

        // Pre-populate with 2,000 completed records directly in StoredHistory for speed
        let mut records = Vec::with_capacity(MAX_DOWNLOAD_RECORDS);
        for i in 1..=MAX_DOWNLOAD_RECORDS as u64 {
            records.push(DownloadRecord {
                record_id: Uuid::new_v4(),
                run_id: history.run_id(),
                native_id: i,
                started_at_ms: i,
                updated_at_ms: i,
                snapshot: snapshot(&format!("file_{i}.bin"), DownloadState::Completed),
            });
        }
        history.history.records = records;
        history.last_native_id = MAX_DOWNLOAD_RECORDS as u64;
        write_history(&path, &history.history).unwrap();

        assert_eq!(history.history.records.len(), MAX_DOWNLOAD_RECORDS);
        let oldest_started_ms = history.history.records[0].started_at_ms;
        assert_eq!(oldest_started_ms, 1);

        // Add 2,001st record via record_start
        let new_native_id = MAX_DOWNLOAD_RECORDS as u64 + 1;
        let new_snap = snapshot("new_file.bin", DownloadState::Completed);
        let new_rec_id = history
            .record_start(new_native_id, new_snap, new_native_id)
            .unwrap();
        assert!(new_rec_id.is_some());

        // Total records must remain strictly 2,000
        assert_eq!(history.history.records.len(), MAX_DOWNLOAD_RECORDS);
        // The record with started_at_ms == 1 must be evicted
        assert!(history
            .history
            .records
            .iter()
            .all(|r| r.started_at_ms != oldest_started_ms));
    }

    /// EF-S3-01: Disk I/O failure preserves in-memory state immutability.
    #[test]
    fn ef_s3_01_disk_io_failure_preserves_memory_immutability() {
        let dir = TestDirectory::new();
        let path = dir.history_path();
        let mut history = DownloadHistory::open(&path).unwrap();

        let s1 = snapshot("file1.bin", DownloadState::Receiving);
        let id1 = history.record_start(1, s1, 100).unwrap();
        assert!(id1.is_some());
        assert_eq!(history.history.records.len(), 1);

        // Intentionally point path to an existing directory to cause I/O failure on replacement
        let blocked_dir = dir.0.join("blocked_dir");
        fs::create_dir(&blocked_dir).unwrap();
        history.path = blocked_dir;

        let s2 = snapshot("file2.bin", DownloadState::Receiving);
        let result = history.record_start(2, s2, 200);
        assert!(result.is_err(), "commit must fail on I/O error");

        // Memory state must NOT be corrupted: records length remains 1, last_native_id remains 1
        assert_eq!(history.history.records.len(), 1);
        assert_eq!(history.history.records[0].native_id, 1);
        assert_eq!(history.last_native_id, 1);
    }
}
