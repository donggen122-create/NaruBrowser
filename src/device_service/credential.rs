//! Remembered credentials are native-only and bound to one profile and server account.

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::{Uuid, Variant};

use super::{endpoint, valid_device_token, valid_id};
use crate::ai::credentials;

const FILE: &str = "sync-credentials.dpapi";
const LOCK: &str = "sync-credentials.lock";
const REFERENCE_PREFIX: &str = "saved:";
const MAX_REQUEST_BYTES: usize = 2048;
const MAX_ENDPOINT_BYTES: usize = 512;
const MAX_CREDENTIALS: usize = 128;
const INVALID: &str = "동기화 자격 정보 요청을 확인하세요.";
const STORAGE: &str = "저장한 동기화 자격 정보를 읽거나 기록하지 못했습니다.";
const STALE: &str = "저장한 동기화 자격 정보가 바뀌었습니다. 상태를 다시 확인하세요.";
const AUTO_STALE: &str = "자동 받기 설정이 바뀌었습니다. 상태를 다시 확인하세요.";
const MISSING: &str = "이 서버와 계정에 저장한 기기 토큰이 없습니다.";
const CAPACITY: &str =
    "저장한 동기화 자격 정보가 너무 많습니다. 사용하지 않는 항목을 지운 뒤 다시 시도하세요.";

#[derive(Deserialize)]
enum Kind {
    #[serde(rename = "naru_sync_credential")]
    SyncCredential,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExpectedReference {
    Reference(String),
    Empty(()),
}

impl ExpectedReference {
    fn check(&self, entry: Option<&Entry>) -> Result<(), String> {
        let expected = match self {
            Self::Reference(reference) if valid_reference(reference) => Some(reference.as_str()),
            Self::Reference(_) => return Err(INVALID.into()),
            Self::Empty(()) => None,
        };
        if expected == entry.map(|entry| entry.reference.as_str()) {
            return Ok(());
        }
        Err(STALE.into())
    }
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
    },
    Save {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        token: String,
        expected_ref: ExpectedReference,
    },
    Use {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
    },
    Forget {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        expected_ref: ExpectedReference,
    },
    AutoStatus {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
    },
    AutoEnable {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        expected_ref: String,
    },
    AutoDisable {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        expected_ref: String,
    },
}

impl Request {
    fn scope(&self) -> Result<Scope, String> {
        let (endpoint, account_id) = match self {
            Self::Status {
                endpoint,
                account_id,
                ..
            }
            | Self::Save {
                endpoint,
                account_id,
                ..
            }
            | Self::Use {
                endpoint,
                account_id,
                ..
            }
            | Self::Forget {
                endpoint,
                account_id,
                ..
            }
            | Self::AutoStatus {
                endpoint,
                account_id,
                ..
            }
            | Self::AutoEnable {
                endpoint,
                account_id,
                ..
            }
            | Self::AutoDisable {
                endpoint,
                account_id,
                ..
            } => (endpoint, account_id),
        };
        Scope::parse(endpoint, account_id)
    }
}

pub(crate) fn manage(profile: &Path, bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(INVALID.into());
    }
    let request: Request = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let scope = request.scope()?;
    let mut store = Store::open(profile)?;
    let index = store.index(&scope);
    let entry = index.map(|i| &store.data.entries[i]);
    match request {
        Request::Status { .. } => Ok(view(entry)),
        Request::Use { .. } => Ok(view(Some(entry.ok_or(MISSING)?))),
        Request::Save {
            expected_ref,
            token,
            ..
        } => {
            expected_ref.check(entry)?;
            if !valid_device_token(&token) {
                return Err(super::TOKEN.into());
            }
            if index.is_none() && store.data.entries.len() >= MAX_CREDENTIALS {
                return Err(CAPACITY.into());
            }
            let entry = Entry {
                scope,
                reference: format!("{REFERENCE_PREFIX}{}", Uuid::new_v4()),
                token,
                auto_grant: None,
            };
            let result = view(Some(&entry));
            if let Some(index) = index {
                store.data.entries[index] = entry;
            } else {
                store.data.entries.push(entry);
            }
            store.commit()?;
            Ok(result)
        }
        Request::Forget { expected_ref, .. } => {
            expected_ref.check(entry)?;
            if let Some(index) = index {
                store.data.entries.remove(index);
                store.commit()?;
            }
            Ok(view(None))
        }
        Request::AutoStatus { .. } => Ok(auto_view(entry)),
        Request::AutoEnable { expected_ref, .. } => store.set_auto(index, expected_ref, true),
        Request::AutoDisable { expected_ref, .. } => store.set_auto(index, expected_ref, false),
    }
}

pub(crate) fn resolve(
    profile: &Path,
    endpoint: &str,
    account_id: &str,
    reference: &str,
) -> Result<String, String> {
    let scope = Scope::parse(endpoint, account_id)?;
    if !valid_reference(reference) {
        return Err(INVALID.into());
    }
    let store = Store::open(profile)?;
    store
        .data
        .entries
        .into_iter()
        .find(|entry| entry.scope == scope && entry.reference == reference)
        .map(|entry| entry.token)
        .ok_or_else(|| STALE.into())
}

fn valid_reference(reference: &str) -> bool {
    reference
        .strip_prefix(REFERENCE_PREFIX)
        .is_some_and(valid_grant_id)
}

fn valid_grant_id(id: &str) -> bool {
    id.len() == 36
        && Uuid::parse_str(id).is_ok_and(|uuid| {
            uuid.get_version_num() == 4
                && uuid.get_variant() == Variant::RFC4122
                && uuid.to_string() == id
        })
}

fn view(entry: Option<&Entry>) -> Value {
    json!({
        "ok": true,
        "saved": entry.is_some(),
        "reference": entry.map(|entry| entry.reference.as_str()),
        "device_id": entry.and_then(|entry| entry.token.split_once('.').map(|(id, _)| id)),
    })
}

fn auto_view(entry: Option<&Entry>) -> Value {
    let grant_id = entry.and_then(|entry| entry.auto_grant.as_deref());
    json!({
        "ok": true,
        "saved": entry.is_some(),
        "enabled": grant_id.is_some(),
        "device_id": entry.and_then(|entry| entry.token.split_once('.').map(|(id, _)| id)),
        "grant_id": grant_id,
    })
}

pub(super) fn auto_accounts(profile: &Path) -> Result<Value, String> {
    let store = Store::open(profile)?;
    let accounts: Vec<_> = store
        .data
        .entries
        .iter()
        .filter_map(|entry| {
            let grant_id = entry.auto_grant.as_deref()?;
            Some(json!({
                "endpoint": entry.scope.endpoint,
                "account_id": entry.scope.account_id,
                "grant_id": grant_id,
            }))
        })
        .collect();
    Ok(json!({"ok": true, "accounts": accounts}))
}

pub(super) fn auto_token(profile: &Path, scope: &Scope, grant_id: &str) -> Result<String, String> {
    granted_entry(profile, scope, grant_id).map(|entry| entry.token)
}

pub(super) fn check_auto_grant(
    profile: &Path,
    scope: &Scope,
    grant_id: &str,
) -> Result<(), String> {
    granted_entry(profile, scope, grant_id).map(drop)
}

fn granted_entry(profile: &Path, scope: &Scope, grant_id: &str) -> Result<Entry, String> {
    if !valid_grant_id(grant_id) {
        return Err(INVALID.into());
    }
    let store = Store::open(profile)?;
    store
        .data
        .entries
        .into_iter()
        .find(|entry| entry.scope == *scope && entry.auto_grant.as_deref() == Some(grant_id))
        .ok_or_else(|| AUTO_STALE.into())
}

#[derive(Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub(super) endpoint: String,
    pub(super) account_id: String,
}

impl Scope {
    pub(super) fn parse(raw_endpoint: &str, account_id: &str) -> Result<Self, String> {
        if raw_endpoint.len() > MAX_ENDPOINT_BYTES || !valid_id(account_id) {
            return Err(INVALID.into());
        }
        let endpoint = endpoint(raw_endpoint)?.origin().ascii_serialization();
        if endpoint.len() > MAX_ENDPOINT_BYTES {
            return Err(INVALID.into());
        }
        Ok(Self {
            endpoint,
            account_id: account_id.to_owned(),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    scope: Scope,
    reference: String,
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_grant: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Data {
    profile: [u8; 32],
    entries: Vec<Entry>,
}

impl Data {
    fn valid_for(&self, profile: [u8; 32]) -> bool {
        let mut scopes = BTreeSet::new();
        let mut references = BTreeSet::new();
        let mut grants = BTreeSet::new();
        self.profile == profile
            && self.entries.len() <= MAX_CREDENTIALS
            && self.entries.iter().all(|entry| {
                Scope::parse(&entry.scope.endpoint, &entry.scope.account_id)
                    .is_ok_and(|canonical| canonical == entry.scope)
                    && valid_device_token(&entry.token)
                    && valid_reference(&entry.reference)
                    && entry
                        .auto_grant
                        .as_ref()
                        .is_none_or(|grant| valid_grant_id(grant) && grants.insert(grant))
                    && scopes.insert(&entry.scope)
                    && references.insert(&entry.reference)
            })
    }
}

struct Store {
    _lock: File,
    path: PathBuf,
    data: Data,
}

impl Store {
    fn open(profile: &Path) -> Result<Self, String> {
        let profile = profile.canonicalize().map_err(|_| STORAGE)?;
        let directory = profile.join(crate::shell_core::DATA_DIR_NAME);
        fs::create_dir_all(&directory).map_err(|_| STORAGE)?;
        // Lock a separate file so replacing the credential snapshot preserves the lock identity.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(LOCK))
            .map_err(|_| STORAGE)?;
        lock.lock().map_err(|_| STORAGE)?;
        let path = directory.join(FILE);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => return Err(STORAGE.into()),
        }
        let profile = profile_fingerprint(&profile);
        let data: Data = credentials::load(&path)
            .map_err(|_| STORAGE)?
            .unwrap_or_else(|| Data {
                profile,
                entries: Vec::new(),
            });
        if !data.valid_for(profile) {
            return Err(STORAGE.into());
        }
        Ok(Self {
            _lock: lock,
            path,
            data,
        })
    }

    fn index(&self, scope: &Scope) -> Option<usize> {
        self.data
            .entries
            .iter()
            .position(|entry| entry.scope == *scope)
    }

    fn commit(&self) -> Result<(), String> {
        credentials::save(&self.path, &self.data).map_err(|_| STORAGE.into())
    }

    fn set_auto(
        &mut self,
        index: Option<usize>,
        expected_ref: String,
        enabled: bool,
    ) -> Result<Value, String> {
        let entry = index.map(|i| &self.data.entries[i]);
        ExpectedReference::Reference(expected_ref).check(entry)?;
        let index = index.ok_or(STALE)?;
        let entry = &mut self.data.entries[index];
        if enabled != entry.auto_grant.is_some() {
            entry.auto_grant = enabled.then(|| Uuid::new_v4().to_string());
            self.commit()?;
        }
        Ok(auto_view(Some(&self.data.entries[index])))
    }
}

pub(crate) fn first_saved_device_client_params(
    profile: &Path,
) -> Result<(String, String, String), String> {
    let mut store = Store::open(profile)?;
    let chosen_idx = store
        .data
        .entries
        .iter()
        .position(|entry| entry.auto_grant.is_some() && valid_device_token(&entry.token))
        .or_else(|| {
            store
                .data
                .entries
                .iter()
                .position(|entry| valid_device_token(&entry.token))
        });

    let mut chosen: Option<(String, String, String)> = None;
    for (idx, mut entry) in store.data.entries.drain(..).enumerate() {
        if Some(idx) == chosen_idx {
            chosen = Some((entry.scope.endpoint, entry.scope.account_id, entry.token));
        } else {
            // SAFETY: Overwriting UTF-8 token bytes with NULs and immediately clearing leaves valid UTF-8.
            unsafe {
                for byte in entry.token.as_mut_vec() {
                    std::ptr::write_volatile(byte, 0);
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                entry.token.clear();
            }
        }
    }

    chosen.ok_or_else(|| {
        "저장된 동기화 기기 자격 정보가 없습니다. 클라우드 동기화에서 기기를 먼저 연결해 주세요."
            .to_owned()
    })
}

fn profile_fingerprint(profile: &Path) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"naru-sync-credential-profile-v1\0");
    for unit in profile.as_os_str().encode_wide() {
        digest.update(unit.to_le_bytes());
    }
    digest.finalize().into()
}

#[cfg(test)]
mod tests {
    use std::{sync::Barrier, thread};

    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    use super::*;
    use crate::agent_rt::test_support::TestDir;

    const SERVER: &str = "https://sync.example.org";
    const ACCOUNT: &str = "home";

    fn token(id: &str, seed: u8) -> String {
        format!("{id}.{}", URL_SAFE_NO_PAD.encode([seed; 32]))
    }

    fn request(operation: &str, endpoint: &str, account_id: &str) -> Value {
        json!({"type": "naru_sync_credential", "operation": operation, "endpoint": endpoint, "account_id": account_id})
    }

    fn run(profile: &Path, body: &Value) -> Result<Value, String> {
        manage(profile, &serde_json::to_vec(body).unwrap())
    }

    fn save(
        profile: &Path,
        endpoint: &str,
        account_id: &str,
        token: &str,
        expected: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = request("save", endpoint, account_id);
        body["token"] = json!(token);
        body["expected_ref"] = json!(expected);
        run(profile, &body)
    }

    fn vault(profile: &Path) -> PathBuf {
        profile.join(crate::shell_core::DATA_DIR_NAME).join(FILE)
    }

    #[test]
    fn remembered_sync_credential_is_encrypted_and_bound_to_profile_server_and_account() {
        let profile = TestDir::new();
        let other = TestDir::new();
        let desk = token("desk", 8);
        let none = json!({"ok": true, "saved": false, "reference": null, "device_id": null});
        assert_eq!(
            run(profile.path(), &request("status", SERVER, ACCOUNT)).unwrap(),
            none
        );
        assert_eq!(
            run(profile.path(), &request("use", SERVER, ACCOUNT)).unwrap_err(),
            MISSING
        );
        assert!(!vault(profile.path()).exists());

        let reply = save(
            profile.path(),
            "https://SYNC.example.org:443/",
            ACCOUNT,
            &desk,
            None,
        )
        .unwrap();
        let reference = reply["reference"].as_str().unwrap();
        assert!(valid_reference(reference));
        assert_eq!(
            reply,
            json!({"ok": true, "saved": true, "reference": reference, "device_id": "desk"})
        );
        assert_eq!(
            reply,
            run(profile.path(), &request("use", SERVER, ACCOUNT)).unwrap()
        );
        assert_eq!(
            reply,
            run(profile.path(), &request("status", SERVER, ACCOUNT)).unwrap()
        );
        assert_eq!(
            resolve(profile.path(), SERVER, ACCOUNT, reference).unwrap(),
            desk
        );

        let encrypted = fs::read(vault(profile.path())).unwrap();
        assert!(!encrypted
            .windows(desk.len())
            .any(|window| window == desk.as_bytes()));
        assert!(serde_json::from_slice::<Value>(&encrypted).is_err());
        let laptop = token("laptop", 11);
        save(profile.path(), SERVER, "other", &laptop, None).unwrap();
        save(
            profile.path(),
            "https://different.example.org",
            ACCOUNT,
            &laptop,
            None,
        )
        .unwrap();
        assert_eq!(
            resolve(profile.path(), SERVER, ACCOUNT, reference).unwrap(),
            desk
        );
        assert!(resolve(profile.path(), SERVER, "other", reference).is_err());
        assert!(resolve(
            profile.path(),
            "https://different.example.org",
            ACCOUNT,
            reference
        )
        .is_err());
        assert_eq!(
            run(other.path(), &request("status", SERVER, ACCOUNT)).unwrap(),
            none
        );
        assert!(resolve(other.path(), SERVER, ACCOUNT, reference).is_err());
        fs::copy(vault(profile.path()), vault(other.path())).unwrap();
        assert!(resolve(other.path(), SERVER, ACCOUNT, reference).is_err());
    }

    #[test]
    fn remembered_sync_credential_rotation_and_forget_require_the_current_reference() {
        let profile = TestDir::new();
        let first = token("desk", 8);
        let second = token("laptop", 11);
        let reply = save(profile.path(), SERVER, ACCOUNT, &first, None).unwrap();
        let old = reply["reference"].as_str().unwrap();
        assert_eq!(
            save(profile.path(), SERVER, ACCOUNT, &second, None).unwrap_err(),
            STALE
        );
        let reply = save(profile.path(), SERVER, ACCOUNT, &second, Some(old)).unwrap();
        let current = reply["reference"].as_str().unwrap();
        assert_ne!(current, old);
        assert_eq!(
            save(profile.path(), SERVER, ACCOUNT, &first, Some(old)).unwrap_err(),
            STALE
        );
        assert!(resolve(profile.path(), SERVER, ACCOUNT, old).is_err());

        let mut forget = request("forget", SERVER, ACCOUNT);
        for wrong_expected in [Value::Null, json!(old)] {
            forget["expected_ref"] = wrong_expected;
            assert_eq!(run(profile.path(), &forget).unwrap_err(), STALE);
        }
        assert_eq!(
            resolve(profile.path(), SERVER, ACCOUNT, current).unwrap(),
            second
        );
        forget["expected_ref"] = json!(current);
        let none = json!({"ok": true, "saved": false, "reference": null, "device_id": null});
        assert_eq!(run(profile.path(), &forget).unwrap(), none);
        assert!(resolve(profile.path(), SERVER, ACCOUNT, current).is_err());
        assert_eq!(
            run(profile.path(), &request("status", SERVER, ACCOUNT)).unwrap(),
            none
        );
        forget["expected_ref"] = Value::Null;
        assert_eq!(run(profile.path(), &forget).unwrap(), none);
    }

    #[test]
    fn remembered_sync_credential_keeps_corrupted_files_and_rejects_malformed_requests() {
        let profile = TestDir::new();
        let mut body = request("save", SERVER, ACCOUNT);
        body["token"] = json!(token("desk", 8));
        assert_eq!(run(profile.path(), &body).unwrap_err(), INVALID);
        assert_eq!(
            run(profile.path(), &request("forget", SERVER, ACCOUNT)).unwrap_err(),
            INVALID
        );
        body["expected_ref"] = json!(37);
        assert_eq!(run(profile.path(), &body).unwrap_err(), INVALID);
        body["expected_ref"] = json!("saved:AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA");
        assert_eq!(run(profile.path(), &body).unwrap_err(), INVALID);
        body["expected_ref"] = Value::Null;
        body["token"] = json!(URL_SAFE_NO_PAD.encode([8; 32]));
        assert_eq!(run(profile.path(), &body).unwrap_err(), super::super::TOKEN);
        let mut status = request("status", SERVER, ACCOUNT);
        status["token"] = json!(token("desk", 8));
        assert_eq!(run(profile.path(), &status).unwrap_err(), INVALID);
        assert!(run(
            profile.path(),
            &request("status", "http://unsafe.example.org", ACCOUNT)
        )
        .is_err());
        assert!(run(profile.path(), &request("status", SERVER, "../wrong")).is_err());

        let desk = token("desk", 8);
        save(profile.path(), SERVER, ACCOUNT, &desk, None).unwrap();
        let path = vault(profile.path());
        let corrupted = b"truncated encrypted state";
        fs::write(&path, corrupted).unwrap();
        assert_eq!(
            run(profile.path(), &request("status", SERVER, ACCOUNT)).unwrap_err(),
            STORAGE
        );
        assert_eq!(
            save(profile.path(), SERVER, ACCOUNT, &desk, None).unwrap_err(),
            STORAGE
        );
        assert_eq!(fs::read(path).unwrap(), corrupted);
    }

    #[test]
    fn remembered_sync_credential_serializes_concurrent_first_saves() {
        let profile = TestDir::new();
        let barrier = Barrier::new(2);
        let save_for = |device, seed| {
            barrier.wait();
            save(profile.path(), SERVER, ACCOUNT, &token(device, seed), None)
        };
        let (left, right) = thread::scope(|scope| {
            let left = scope.spawn(|| save_for("desk", 8));
            let right = scope.spawn(|| save_for("laptop", 11));
            (left.join().unwrap(), right.join().unwrap())
        });
        match (left, right) {
            (Ok(saved), Err(stale)) | (Err(stale), Ok(saved)) => {
                assert_eq!(stale, STALE);
                assert_eq!(
                    saved,
                    run(profile.path(), &request("status", SERVER, ACCOUNT)).unwrap()
                );
            }
            result => panic!("expected one successful save: {result:?}"),
        }
    }

    #[test]
    fn auto_receive_credential_migrates_off_and_uses_fresh_opt_in_grants() {
        let profile = TestDir::new();
        let path = profile.path();
        let desk = token("desk", 8);
        let auto_status = request("auto_status", SERVER, ACCOUNT);
        let absent = json!({
            "ok": true, "saved": false, "enabled": false, "device_id": null, "grant_id": null,
        });
        assert_eq!(run(path, &auto_status).unwrap(), absent);

        let saved = save(path, SERVER, ACCOUNT, &desk, None).unwrap();
        let saved_ref = saved["reference"].as_str().unwrap();
        // The previous schema only had these three entry fields.
        let disk = credentials::load::<Value>(&vault(path)).unwrap().unwrap();
        assert!(disk["entries"][0].get("auto_grant").is_none());
        assert_eq!(
            run(path, &request("status", SERVER, ACCOUNT)).unwrap(),
            saved
        );
        let off = json!({
            "ok": true, "saved": true, "enabled": false, "device_id": "desk", "grant_id": null,
        });
        assert_eq!(run(path, &auto_status).unwrap(), off);
        assert_eq!(
            auto_accounts(path).unwrap(),
            json!({"ok": true, "accounts": []})
        );

        let mut enable = request("auto_enable", SERVER, ACCOUNT);
        assert_eq!(run(path, &enable).unwrap_err(), INVALID);
        enable["expected_ref"] = Value::Null;
        assert_eq!(run(path, &enable).unwrap_err(), INVALID);
        enable["expected_ref"] = json!(saved_ref);
        let enabled = run(path, &enable).unwrap();
        let grant = enabled["grant_id"].as_str().unwrap();
        assert!(valid_grant_id(grant));
        assert_eq!(
            enabled,
            json!({
                "ok": true, "saved": true, "enabled": true, "device_id": "desk", "grant_id": grant,
            })
        );
        let before = fs::read(vault(path)).unwrap();
        assert_eq!(run(path, &enable).unwrap(), enabled);
        assert_eq!(fs::read(vault(path)).unwrap(), before);
        assert_eq!(run(path, &auto_status).unwrap(), enabled);
        assert_eq!(
            auto_accounts(path).unwrap(),
            json!({"ok": true, "accounts": [{"endpoint": SERVER, "account_id": ACCOUNT, "grant_id": grant}]}),
        );
        let scope = Scope::parse(SERVER, ACCOUNT).unwrap();
        let other = Scope::parse(SERVER, "other").unwrap();
        assert_eq!(auto_token(path, &scope, grant).unwrap(), desk);
        assert_eq!(auto_token(path, &other, grant).unwrap_err(), AUTO_STALE);

        let mut disable = request("auto_disable", SERVER, ACCOUNT);
        disable["expected_ref"] = json!(saved_ref);
        assert_eq!(run(path, &disable).unwrap(), off);
        assert_eq!(
            check_auto_grant(path, &scope, grant).unwrap_err(),
            AUTO_STALE
        );
        let reenabled = run(path, &enable).unwrap();
        let second = reenabled["grant_id"].as_str().unwrap();
        assert_ne!(second, grant);

        let current = save(path, SERVER, ACCOUNT, &desk, Some(saved_ref)).unwrap();
        let current_ref = current["reference"].as_str().unwrap();
        assert_eq!(run(path, &disable).unwrap_err(), STALE);
        assert_eq!(run(path, &enable).unwrap_err(), STALE);
        assert_eq!(
            check_auto_grant(path, &scope, second).unwrap_err(),
            AUTO_STALE
        );
        assert_eq!(run(path, &auto_status).unwrap(), off);
        enable["expected_ref"] = json!(current_ref);
        let third = run(path, &enable).unwrap();
        let third = third["grant_id"].as_str().unwrap();
        let mut forget = request("forget", SERVER, ACCOUNT);
        forget["expected_ref"] = json!(current_ref);
        run(path, &forget).unwrap();
        assert_eq!(
            check_auto_grant(path, &scope, third).unwrap_err(),
            AUTO_STALE
        );
        assert_eq!(run(path, &auto_status).unwrap(), absent);
    }
}
