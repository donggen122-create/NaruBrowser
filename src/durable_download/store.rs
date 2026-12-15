//! The download page's per-profile list. Only a job recorded here can be controlled.
use super::{
    check_download_url, BitsDownloads, ComApartment, DownloadScope, DownloadState, DownloadStatus,
    DurableDownloadError, DurableJobId,
};
use crate::agent_rt::browser::{
    hold_session_directories, open_session_file, HeldSessionDirectories,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::windows::fs::MetadataExt;
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 32;
const STORE_ERROR: &str = "다운로드 보관 폴더를 읽거나 쓸 수 없습니다.";
const NAME_ERROR: &str = "저장할 파일 이름을 한 개 입력해 주세요.";
const GONE: &str = "이 프로필에 해당 다운로드가 없습니다.";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    List,
    Start { url: String, name: String },
    Pause { id: String },
    Resume { id: String },
    Save { id: String },
    Remove { id: String },
}

#[derive(Serialize, Deserialize)]
struct Record {
    name: String,
    origin: String,
    created: u64,
}

fn filename_ok(name: &str) -> bool {
    crate::session_artifacts::safe_file_name(name)
        && name.encode_utf16().count() <= 120
        && !name
            .chars()
            .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn failure(error: DurableDownloadError) -> String {
    match error {
        DurableDownloadError::Unavailable => "Windows 백그라운드 전송 서비스를 사용할 수 없습니다.",
        DurableDownloadError::InvalidUrl => {
            "사용자 정보나 #이 없는 직접 HTTPS 파일 주소를 입력해 주세요."
        }
        DurableDownloadError::UnsafeStaging | DurableDownloadError::InvalidScope => STORE_ERROR,
        DurableDownloadError::NotFound => {
            "Windows에서 해당 전송을 찾지 못했습니다. 목록을 새로 고쳐 주세요."
        }
        DurableDownloadError::WrongState => "현재 전송 상태에서는 이 작업을 할 수 없습니다.",
        DurableDownloadError::RedirectRejected => {
            "주소가 다른 위치로 이동했습니다. 최종 파일 주소를 입력해 주세요."
        }
        DurableDownloadError::Failed => "Windows가 다운로드 작업을 처리하지 못했습니다.",
    }
    .into()
}

fn with_bits<T>(
    operation: impl FnOnce(&BitsDownloads<'_>) -> Result<T, DurableDownloadError>,
) -> Result<T, DurableDownloadError> {
    let apartment = ComApartment::enter()?;
    let bits = BitsDownloads::connect(&apartment)?;
    operation(&bits)
}

// Different files may be controlled at the same time, even while a user has a folder dialog open.
static BUSY: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
struct Operation(PathBuf);
impl Operation {
    fn reserve(key: PathBuf) -> Result<Self, String> {
        if BUSY.lock().map_err(|_| STORE_ERROR)?.insert(key.clone()) {
            Ok(Self(key))
        } else {
            Err("같은 다운로드 작업을 이미 처리하고 있습니다.".into())
        }
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        if let Ok(mut busy) = BUSY.lock() {
            busy.remove(&self.0);
        }
    }
}

struct Store {
    dir: PathBuf,
    scope: DownloadScope,
    _held: HeldSessionDirectories,
}

impl Store {
    fn open(profile: &Path, create: bool) -> Result<Option<Self>, String> {
        let root = profile.canonicalize().map_err(|_| STORE_ERROR)?;
        let mut dir = root.clone();
        let mut held = hold_session_directories(&root, &dir).map_err(|_| STORE_ERROR)?;
        for part in ["naru", "background-downloads"] {
            dir.push(part);
            match fs::symlink_metadata(&dir) {
                Ok(m) if m.is_dir() && m.file_attributes() & 0x400 == 0 => (),
                Ok(_) => return Err(STORE_ERROR.into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !create {
                        return Ok(None);
                    }
                    if let Err(e) = fs::create_dir(&dir) {
                        if e.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(STORE_ERROR.into());
                        }
                    }
                }
                Err(_) => return Err(STORE_ERROR.into()),
            }
            held = hold_session_directories(&root, &dir).map_err(|_| STORE_ERROR)?;
        }
        use std::os::windows::ffi::OsStrExt;
        let mut hash = Sha256::new();
        for unit in root.as_os_str().encode_wide() {
            hash.update(unit.to_le_bytes());
        }
        let key = format!("{:x}", hash.finalize());
        let scope = DownloadScope::new(&key, profile, &profile.join("naru/background-downloads"))
            .map_err(failure)?;
        Ok(Some(Self {
            dir,
            scope,
            _held: held,
        }))
    }

    fn record_path(&self, id: DurableJobId) -> PathBuf {
        self.dir.join(format!("{}.json", id.to_hex()))
    }

    fn read(&self, id: DurableJobId) -> Result<Record, String> {
        let file = open_session_file(&self.record_path(id)).map_err(|_| GONE)?;
        let mut raw = Vec::new();
        file.take(8193)
            .read_to_end(&mut raw)
            .map_err(|_| STORE_ERROR)?;
        if raw.len() > 8192 {
            return Err(STORE_ERROR.into());
        }
        let record: Record = serde_json::from_slice(&raw).map_err(|_| STORE_ERROR)?;
        let parsed = url::Url::parse(&record.origin).map_err(|_| STORE_ERROR)?;
        if !filename_ok(&record.name)
            || !matches!(parsed.scheme(), "http" | "https")
            || parsed.origin().ascii_serialization() != record.origin
        {
            return Err(STORE_ERROR.into());
        }
        Ok(record)
    }

    fn insert(&self, id: DurableJobId, record: &Record) -> Result<(), String> {
        let tmp = self
            .dir
            .join(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|_| STORE_ERROR)?;
        let result = (|| {
            serde_json::to_writer(&mut f, record).map_err(std::io::Error::other)?;
            f.flush()?;
            f.sync_all()?;
            drop(f);
            crate::ai_workspace::move_new(&tmp, &self.record_path(id))
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result.map_err(|_| STORE_ERROR.into())
    }

    fn ids(&self) -> Result<Vec<DurableJobId>, String> {
        let mut ids = Vec::new();
        for entry in self.dir.read_dir().map_err(|_| STORE_ERROR)? {
            let entry = entry.map_err(|_| STORE_ERROR)?;
            let name = entry.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(DurableJobId::parse)
            {
                ids.push(id);
                if ids.len() > LIMIT {
                    return Err(STORE_ERROR.into());
                }
            }
        }
        Ok(ids)
    }

    fn completed(&self, id: DurableJobId) -> Result<Option<u64>, String> {
        match fs::symlink_metadata(self.scope.staged_file(id)) {
            Ok(m) if m.is_file() && m.file_attributes() & 0x400 == 0 => Ok(Some(m.len())),
            Ok(_) => Err(STORE_ERROR.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(STORE_ERROR.into()),
        }
    }

    fn list(&self) -> Result<Value, String> {
        let mut records = self
            .ids()?
            .into_iter()
            .map(|id| Ok((id, self.read(id)?)))
            .collect::<Result<Vec<_>, String>>()?;
        if records.is_empty() {
            return Ok(json!({"ok":true,"items":[]}));
        }
        records.sort_by_key(|(id, record)| (std::cmp::Reverse(record.created), id.to_hex()));
        let mut jobs = Vec::with_capacity(records.len());
        for (id, record) in records {
            jobs.push((id, record, self.completed(id)?));
        }
        let mut rows = Vec::with_capacity(jobs.len());
        let com = jobs
            .iter()
            .any(|(_, _, size)| size.is_none())
            .then(ComApartment::enter)
            .and_then(Result::ok);
        let bits = com
            .as_ref()
            .and_then(|com| BitsDownloads::connect(com).ok());
        for (id, record, completed) in jobs {
            let (state, received, total, detail) = if let Some(size) = completed {
                ("ready", size, Some(size), None)
            } else if let Some(status) = bits.as_ref().and_then(|b| b.query(&self.scope, id).ok()) {
                describe(status)
            } else {
                ("unavailable", 0, None, None)
            };
            rows.push(json!({"id":id.to_hex(), "name":record.name, "state":state, "received":received, "total":total, "detail":detail}));
        }
        Ok(json!({"ok":true, "items":rows}))
    }
}

fn describe(status: DownloadStatus) -> (&'static str, u64, Option<u64>, Option<String>) {
    use super::DownloadFailure;
    let detail = match status.state {
        DownloadState::Retrying(reason) | DownloadState::Failed(reason) => Some(match reason {
            DownloadFailure::HttpStatus(300..=399) | DownloadFailure::RedirectRejected => {
                "이 주소는 다른 위치로 이동합니다. 최종 파일 주소를 사용하세요.".into()
            }
            DownloadFailure::HttpStatus(code) => format!("서버가 HTTP {code}로 응답했습니다."),
            DownloadFailure::RangeUnsupported => {
                "서버가 파일의 일부부터 받는 기능을 지원하지 않습니다.".into()
            }
            DownloadFailure::SizeUnknown => "서버에서 전체 파일 크기를 제공하지 않았습니다.".into(),
            DownloadFailure::Network => "네트워크 연결을 확인해 주세요.".into(),
            DownloadFailure::LocalFile => {
                "임시 파일을 기록하지 못했습니다. 디스크 공간을 확인해 주세요.".into()
            }
            DownloadFailure::Server | DownloadFailure::Other => {
                "Windows가 전송을 마치지 못했습니다.".into()
            }
        }),
        _ => None,
    };
    let state = match status.state {
        DownloadState::Queued | DownloadState::Connecting => "queued",
        DownloadState::Transferring => "receiving",
        DownloadState::Paused => "paused",
        DownloadState::Retrying(_) => "retrying",
        DownloadState::Failed(_) => "error",
        DownloadState::Transferred | DownloadState::Finalized => "ready",
        DownloadState::Cancelled => "unavailable",
    };
    (state, status.bytes_transferred, status.bytes_total, detail)
}

/// Called only for the validated, top-level download page in a regular Naru profile.
pub fn handle(profile: &Path, owner: isize, body: &[u8]) -> Result<Value, String> {
    if body.len() > 8192 {
        return Err("요청이 너무 깁니다.".into());
    }
    let action: Action =
        serde_json::from_slice(body).map_err(|_| "다운로드 요청을 읽을 수 없습니다.")?;
    if let Action::Start { ref url, ref name } = action {
        if !filename_ok(name) {
            return Err(NAME_ERROR.into());
        }
        check_download_url(url).map_err(failure)?;
    }
    let Some(store) = Store::open(profile, matches!(action, Action::Start { .. }))? else {
        return if matches!(action, Action::List) {
            Ok(json!({"ok":true,"items":[]}))
        } else {
            Err(GONE.into())
        };
    };
    if matches!(action, Action::List) {
        return store.list();
    }
    if let Action::Start { url, name } = action {
        let _lease = Operation::reserve(store.dir.join("start"))?;
        if store.ids()?.len() >= LIMIT {
            return Err(
                "보관 중인 다운로드가 32개입니다. 목록에서 항목을 지운 뒤 다시 시도하세요.".into(),
            );
        }
        let origin = check_download_url(&url)
            .map_err(failure)?
            .origin()
            .ascii_serialization();
        let record = Record {
            name,
            origin,
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        let com = ComApartment::enter().map_err(failure)?;
        let bits = BitsDownloads::connect(&com).map_err(failure)?;
        let job = bits.create(&store.scope, &url).map_err(failure)?;
        if let Err(e) = store.insert(job.id, &record) {
            let _ = bits.cancel(&store.scope, job.id);
            return Err(e);
        }
        if let Err(e) = bits.resume(&store.scope, job.id) {
            return Err(failure(e));
        }
        return Ok(json!({"ok":true,"message":"Windows에서 다운로드를 시작했습니다."}));
    }
    let id = match &action {
        Action::Pause { id }
        | Action::Resume { id }
        | Action::Save { id }
        | Action::Remove { id } => DurableJobId::parse(id),
        _ => None,
    }
    .ok_or(GONE)?;
    let _lease = Operation::reserve(store.record_path(id))?;
    let record = store.read(id)?;
    let message = match action {
        Action::Pause { .. } => {
            with_bits(|bits| bits.pause(&store.scope, id)).map_err(failure)?;
            "일시중지했습니다."
        }
        Action::Resume { .. } => {
            with_bits(|bits| bits.resume(&store.scope, id)).map_err(failure)?;
            "이어받기를 요청했습니다."
        }
        Action::Remove { .. } => {
            let staged = store.completed(id)?;
            if staged.is_none() {
                match with_bits(|bits| bits.cancel(&store.scope, id)) {
                    Ok(()) | Err(DurableDownloadError::NotFound) => (),
                    Err(e) => return Err(failure(e)),
                }
            }
            if staged.is_some() {
                fs::remove_file(store.scope.staged_file(id)).map_err(|_| STORE_ERROR)?;
            }
            fs::remove_file(store.record_path(id)).map_err(|_| STORE_ERROR)?;
            "목록에서 지웠습니다."
        }
        Action::Save { .. } => {
            if store.completed(id)?.is_none() {
                with_bits(|bits| bits.finalize(&store.scope, id)).map_err(failure)?;
            }
            let Some(folder) = crate::folder_picker::pick_folder()? else {
                return Ok(json!({"ok":true,"message":"저장을 취소했습니다."}));
            };
            super::export::save_to_folder(
                &store.dir.join(id.staging_leaf()),
                &folder,
                &record.name,
                &record.origin,
                owner,
            )?;
            "선택한 폴더에 파일을 저장했습니다."
        }
        _ => unreachable!(),
    };
    Ok(json!({"ok":true,"message":message}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finalized_record_survives_reopening_and_removal_keeps_the_export() {
        let root =
            std::env::temp_dir().join(format!("naru-transfer-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        let list = br#"{"action":"list"}"#;
        assert_eq!(handle(&root, 0, list).unwrap()["items"], json!([]));
        assert!(!root.join("naru").exists());
        let id = DurableJobId::parse("0123456789abcdef0123456789abcdef").unwrap();
        {
            let store = Store::open(&root, true).unwrap().unwrap();
            store
                .insert(
                    id,
                    &Record {
                        name: "자료.txt".into(),
                        origin: "https://example.invalid".into(),
                        created: 1,
                    },
                )
                .unwrap();
            fs::write(store.scope.staged_file(id), b"sample").unwrap();
        }
        let exported = root.join("user-copy.txt");
        fs::write(&exported, b"sample").unwrap();
        let reply = handle(&root, 0, list).unwrap();
        assert_eq!(reply["items"][0]["state"], "ready");
        assert_eq!(reply["items"][0]["received"], 6);
        assert!(handle(&root, 0, br#"{"action":"remove","id":"../user-copy.txt"}"#).is_err());
        let remove = serde_json::to_vec(&json!({"action":"remove","id":id.to_hex()})).unwrap();
        handle(&root, 0, &remove).unwrap();
        assert_eq!(fs::read(&exported).unwrap(), b"sample");
        assert_eq!(handle(&root, 0, list).unwrap()["items"], json!([]));
        fs::remove_file(exported).unwrap();
        fs::remove_dir(root.join("naru/background-downloads")).unwrap();
        fs::remove_dir(root.join("naru")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
