//! The OAuth credentials of the MCP servers (the specification, 3.9 to
//! 3.11): the registered client, the tokens, the PKCE verifier of a login in
//! progress and the client secret the user typed.
//!
//! Credentials are kept in the system secure store, one entry per
//! server. Naru keeps the same entries in one file,
//! `<profile>\naru\ai\mcp-credentials.dpapi`, sealed with DPAPI for this
//! Windows user like the credentials of the AI providers.
//!
//! - An entry is bound to an *identity*: the address of the server and its
//!   client id. An entry of another identity reads as empty and is replaced
//!   by the next save, so a token never goes to another server.
//! - A *generation* is counted in memory per server and raised whenever its
//!   entry is deleted as a whole. Who writes says which generation it began
//!   with; a flow that began before a deletion cannot bring the entry back.
//! - A deletion that cannot be written is remembered in
//!   `mcp-credential-cleanup.json` and done at the next start.

use super::zeroize::{wipe_json_map, wipe_string, SecretBytes};
use crate::{ai::credentials::protect, ai_workspace::replace_file};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use uuid::Uuid;

pub(super) const FILE_NAME: &str = "mcp-credentials.dpapi";
pub(super) const CLEANUP_FILE_NAME: &str = "mcp-credential-cleanup.json";
const VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) const CHANGED: &str = "OAuth 인증 정보가 갱신 도중 바뀌었습니다.";
const BLOCKED: &str =
    "MCP 인증 정보 파일을 읽지 못해 원본을 보존합니다. 인증 정보를 저장하지 않습니다.";
const WRITE_FAILED: &str = "MCP 인증 정보를 저장하지 못했습니다.";

/// What is kept for one server.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Credential {
    /// The normalized address of the server, `|` and its client id.
    pub identity: String,
    /// The answer of the dynamic client registration, kept whole.
    #[serde(
        rename = "clientInformation",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub client_information: Option<Map<String, Value>>,
    /// The token response, kept whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Map<String, Value>>,
    #[serde(
        rename = "codeVerifier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub code_verifier: Option<String>,
    /// The secret of a client the user registered by hand.
    #[serde(
        rename = "clientSecret",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub client_secret: Option<String>,
}

impl Credential {
    fn is_empty(&self) -> bool {
        self.client_information.is_none()
            && self.tokens.is_none()
            && self.code_verifier.is_none()
            && self.client_secret.is_none()
    }

    pub(super) fn token(&self, key: &str) -> Option<&str> {
        self.tokens.as_ref()?.get(key)?.as_str()
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("identity", &self.identity)
            .field("has_client_information", &self.client_information.is_some())
            .field("has_tokens", &self.tokens.is_some())
            .field("has_code_verifier", &self.code_verifier.is_some())
            .field("has_client_secret", &self.client_secret.is_some())
            .finish()
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        wipe_string(&mut self.identity);
        if let Some(mut info) = self.client_information.take() {
            wipe_json_map(&mut info);
        }
        if let Some(mut tokens) = self.tokens.take() {
            wipe_json_map(&mut tokens);
        }
        if let Some(mut verifier) = self.code_verifier.take() {
            wipe_string(&mut verifier);
        }
        if let Some(mut secret) = self.client_secret.take() {
            wipe_string(&mut secret);
        }
    }
}

/// What an invalidation removes (the specification, 3.11). All five scopes
/// of the specification are here; as there, only `All`, `Tokens` and
/// `Verifier` have a caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum Scope {
    All,
    Client,
    Tokens,
    Verifier,
    /// Nothing: what discovery found is never stored.
    Discovery,
}

#[derive(Serialize, Deserialize)]
struct FileData {
    version: u32,
    servers: BTreeMap<String, Credential>,
}

#[derive(Default, Serialize, Deserialize)]
struct Cleanup {
    servers: BTreeSet<String>,
}

struct Inner {
    servers: BTreeMap<String, Credential>,
    generations: HashMap<String, u64>,
    revisions: HashMap<String, u64>,
    /// Deleted in memory, perhaps still in the file.
    pending: BTreeSet<String>,
    /// The file could not be read or moved aside: it is never replaced.
    blocked: bool,
}

pub(super) struct Credentials {
    directory: PathBuf,
    inner: Mutex<Inner>,
}

impl Credentials {
    /// Opens the credentials below `data_dir` (`<profile>\naru`) and does
    /// the deletions an earlier run could not write.
    pub(super) fn open(data_dir: &Path) -> Self {
        let directory = data_dir.join("ai");
        let path = directory.join(FILE_NAME);
        let mut inner = Inner {
            servers: BTreeMap::new(),
            generations: HashMap::new(),
            revisions: HashMap::new(),
            pending: BTreeSet::new(),
            blocked: false,
        };
        match read(&path) {
            Ok(Some(servers)) => inner.servers = servers,
            Ok(None) => {}
            // Sealed for another Windows user, or damaged: kept aside.
            Err(true) => {
                let aside =
                    path.with_file_name(format!("{FILE_NAME}.corrupt-{}", super::unix_millis()));
                inner.blocked = aside.exists() || fs::rename(&path, &aside).is_err();
            }
            Err(false) => inner.blocked = true,
        }
        inner.pending = fs::read(directory.join(CLEANUP_FILE_NAME))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Cleanup>(&bytes).ok())
            .map(|cleanup| cleanup.servers)
            .unwrap_or_default();
        let store = Self {
            directory,
            inner: Mutex::new(inner),
        };
        {
            let mut inner = store.lock();
            if !inner.pending.is_empty() {
                let pending = inner.pending.clone();
                inner.servers.retain(|name, _| !pending.contains(name));
                // A failure leaves the list for the next start.
                let _ = store.write(&mut inner);
            }
        }
        store
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The generation of the entry of `name` now.
    pub(super) fn generation(&self, name: &str) -> u64 {
        self.lock().generations.get(name).copied().unwrap_or(0)
    }

    /// The revision of the entry of `name` now (incremented on every mutation).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn revision(&self, name: &str) -> u64 {
        self.lock().revisions.get(name).copied().unwrap_or(0)
    }

    /// The entry of `name` together with its current optimistic CAS revision.
    pub(super) fn read_with_revision(&self, name: &str, identity: &str) -> (Credential, u64) {
        let inner = self.lock();
        let revision = inner.revisions.get(name).copied().unwrap_or(0);
        let credential = inner
            .servers
            .get(name)
            .filter(|credential| credential.identity == identity)
            .cloned()
            .unwrap_or_else(|| {
                let mut empty = Credential::default();
                empty.identity = identity.to_owned();
                empty
            });
        (credential, revision)
    }

    /// The entry of `name`, empty when there is none or when it belongs to
    /// another identity.
    pub(super) fn read(&self, name: &str, identity: &str) -> Credential {
        self.read_with_revision(name, identity).0
    }

    /// Changes the entry of `name` and binds it to `identity`; what an
    /// entry of another identity held is dropped. With `generation`, the
    /// change is refused when the entry was deleted since.
    pub(super) fn update(
        &self,
        name: &str,
        identity: &str,
        generation: Option<u64>,
        edit: impl FnOnce(&mut Credential),
    ) -> Result<(), String> {
        let mut inner = self.lock();
        let current = inner.generations.get(name).copied().unwrap_or(0);
        if generation.is_some_and(|generation| generation != current) {
            return Err(CHANGED.into());
        }
        let before = inner.servers.get(name).cloned();
        let mut credential = before
            .clone()
            .filter(|credential| credential.identity == identity)
            .unwrap_or_default();
        edit(&mut credential);
        credential.identity = identity.to_owned();
        let after = (!credential.is_empty()).then_some(credential);
        if after == before {
            return Ok(());
        }
        match &after {
            Some(credential) => inner.servers.insert(name.to_owned(), credential.clone()),
            None => inner.servers.remove(name),
        };
        if let Err(error) = self.write(&mut inner) {
            // Nothing changed: the file still says what it said.
            match before {
                Some(credential) => inner.servers.insert(name.to_owned(), credential),
                None => inner.servers.remove(name),
            };
            return Err(error);
        }
        *inner.revisions.entry(name.to_owned()).or_insert(0) += 1;
        Ok(())
    }

    /// Optimistic compare-and-swap update: refuses with `CHANGED` if either
    /// `expected_generation` or `expected_revision` moved since the caller
    /// inspected the entry, preventing concurrent token refresh lost updates.
    pub(super) fn update_cas(
        &self,
        name: &str,
        identity: &str,
        expected_generation: Option<u64>,
        expected_revision: u64,
        edit: impl FnOnce(&mut Credential),
    ) -> Result<u64, String> {
        let mut inner = self.lock();
        let current_gen = inner.generations.get(name).copied().unwrap_or(0);
        if expected_generation.is_some_and(|generation| generation != current_gen) {
            return Err(CHANGED.into());
        }
        let current_rev = inner.revisions.get(name).copied().unwrap_or(0);
        if current_rev != expected_revision {
            return Err(CHANGED.into());
        }
        let before = inner.servers.get(name).cloned();
        let mut credential = before
            .clone()
            .filter(|credential| credential.identity == identity)
            .unwrap_or_default();
        edit(&mut credential);
        credential.identity = identity.to_owned();
        let after = (!credential.is_empty()).then_some(credential);
        if after == before {
            return Ok(current_rev);
        }
        match &after {
            Some(credential) => inner.servers.insert(name.to_owned(), credential.clone()),
            None => inner.servers.remove(name),
        };
        if let Err(error) = self.write(&mut inner) {
            match before {
                Some(credential) => inner.servers.insert(name.to_owned(), credential),
                None => inner.servers.remove(name),
            };
            return Err(error);
        }
        let next_rev = current_rev + 1;
        inner.revisions.insert(name.to_owned(), next_rev);
        Ok(next_rev)
    }

    /// Deletes the whole entry of `name` and raises its generation. In
    /// memory the entry is gone whatever happens; `Err` when the file still
    /// holds it, which the next start repairs.
    pub(super) fn remove(&self, name: &str) -> Result<(), String> {
        let mut inner = self.lock();
        *inner.generations.entry(name.to_owned()).or_insert(0) += 1;
        *inner.revisions.entry(name.to_owned()).or_insert(0) += 1;
        if inner.servers.remove(name).is_none() {
            return Ok(());
        }
        let written = self.write(&mut inner);
        if written.is_err() {
            inner.pending.insert(name.to_owned());
            let cleanup = Cleanup {
                servers: inner.pending.clone(),
            };
            if let Ok(bytes) = serde_json::to_vec(&cleanup) {
                let _ = write_file(&self.directory, CLEANUP_FILE_NAME, &bytes);
            }
        }
        written
    }

    /// Removes a part of the entry, unless the entry was deleted since
    /// `generation` was read.
    pub(super) fn invalidate(
        &self,
        name: &str,
        identity: &str,
        generation: u64,
        scope: Scope,
    ) -> Result<(), String> {
        if self.generation(name) != generation {
            return Ok(());
        }
        match scope {
            Scope::All => self.remove(name),
            Scope::Client => self.update(name, identity, Some(generation), |credential| {
                credential.client_information = None;
            }),
            Scope::Tokens => self.update(name, identity, Some(generation), |credential| {
                credential.tokens = None;
            }),
            Scope::Verifier => self.update(name, identity, Some(generation), |credential| {
                credential.code_verifier = None;
            }),
            Scope::Discovery => Ok(()),
        }
    }

    /// The names with an entry, sorted: the index of the store.
    #[cfg(test)]
    pub(super) fn names(&self) -> Vec<String> {
        self.lock().servers.keys().cloned().collect()
    }

    /// Seals and writes every entry. A successful write also settles the
    /// deletions that were waiting.
    fn write(&self, inner: &mut Inner) -> Result<(), String> {
        if inner.blocked {
            return Err(BLOCKED.into());
        }
        let plain = SecretBytes::new(
            serde_json::to_vec(&FileData {
                version: VERSION,
                servers: inner.servers.clone(),
            })
            .map_err(|_| WRITE_FAILED)?,
        );
        let sealed = protect(plain.as_slice(), true)?;
        drop(plain);
        write_file(&self.directory, FILE_NAME, &sealed).map_err(|_| WRITE_FAILED)?;
        if !inner.pending.is_empty() {
            inner.pending.clear();
            let _ = fs::remove_file(self.directory.join(CLEANUP_FILE_NAME));
        }
        Ok(())
    }
}

/// `Err(true)`: the file is there and cannot be understood; `Err(false)`:
/// it cannot be read at all.
fn read(path: &Path) -> Result<Option<BTreeMap<String, Credential>>, bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(false),
    };
    // Not something this module wrote: it is left where it is.
    if !metadata.is_file() {
        return Err(false);
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(true);
    }
    let sealed = fs::read(path).map_err(|_| false)?;
    let plain = SecretBytes::new(protect(&sealed, false).map_err(|_| true)?);
    let data: FileData = serde_json::from_slice(plain.as_slice()).map_err(|_| true)?;
    drop(plain);
    if data.version != VERSION {
        return Err(true);
    }
    Ok(Some(data.servers))
}

/// Writes `bytes` to `name` in `directory` with an atomic replace.
pub(super) fn write_file(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let target = directory.join(name);
    let temporary = directory.join(format!("{name}.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let replaced = written.and_then(|()| replace_file(&temporary, &target));
    if replaced.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("naru-mcp-cred-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join("ai").join(name)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    const ID: &str = "https://mcp.example.com/mcp|";

    fn filled(store: &Credentials, name: &str, identity: &str) {
        store
            .update(name, identity, None, |credential| {
                credential.client_information = Some(object(json!({
                    "client_id": "client-zq1", "client_secret": "registered-secret-zq2",
                    "client_id_issued_at": 1794500000, "redirect_uris": ["http://127.0.0.1:21421/mcp/oauth/callback"]})));
                credential.tokens = Some(object(json!({
                    "access_token": "access-zq3", "token_type": "Bearer", "expires_in": 3600,
                    "scope": "read write", "refresh_token": "refresh-zq4", "extra": {"kept": true}})));
                credential.code_verifier = Some("verifier-zq5".into());
                credential.client_secret = Some("typed-secret-zq6".into());
            })
            .unwrap();
    }

    #[test]
    fn an_entry_keeps_every_field_and_the_file_holds_nothing_in_plain_text() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        assert!(store.read("granola", ID).is_empty());
        filled(&store, "granola", ID);
        filled(&store, "another", "http://127.0.0.1:3845/mcp|my-client");
        assert_eq!(store.names(), ["another", "granola"]);

        let sealed = fs::read(dir.file(FILE_NAME)).unwrap();
        for plain in [
            "zq1",
            "zq2",
            "zq3",
            "zq4",
            "zq5",
            "zq6",
            "granola",
            "access_token",
        ] {
            assert!(
                !sealed
                    .windows(plain.len())
                    .any(|window| window == plain.as_bytes()),
                "{plain}"
            );
        }
        // The schema of an entry, as the file holds it once it is opened.
        let plain: Value = serde_json::from_slice(&protect(&sealed, false).unwrap()).unwrap();
        assert_eq!(plain["version"], 1);
        assert_eq!(
            plain["servers"]["granola"],
            json!({"identity": ID,
                "clientInformation": {"client_id": "client-zq1",
                    "client_secret": "registered-secret-zq2", "client_id_issued_at": 1794500000,
                    "redirect_uris": ["http://127.0.0.1:21421/mcp/oauth/callback"]},
                "tokens": {"access_token": "access-zq3", "token_type": "Bearer",
                    "expires_in": 3600, "scope": "read write", "refresh_token": "refresh-zq4",
                    "extra": {"kept": true}},
                "codeVerifier": "verifier-zq5", "clientSecret": "typed-secret-zq6"})
        );

        // A new start reads the same entries.
        let reopened = Credentials::open(&dir.0);
        let credential = reopened.read("granola", ID);
        assert_eq!(credential.token("access_token"), Some("access-zq3"));
        assert_eq!(credential.token("refresh_token"), Some("refresh-zq4"));
        assert_eq!(credential.code_verifier.as_deref(), Some("verifier-zq5"));
        assert!(credential == store.read("granola", ID));
    }

    #[test]
    fn an_entry_of_another_identity_reads_as_empty_and_is_replaced() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        filled(&store, "server", ID);
        // The address or the client id changed: nothing of the old entry is
        // handed out.
        let other = "https://other.example.com/mcp|";
        let read = store.read("server", other);
        assert!(read.is_empty());
        assert_eq!(read.identity, other);
        assert!(store
            .read("server", "https://mcp.example.com/mcp|client")
            .is_empty());
        // The old entry is still there for its own identity...
        assert_eq!(
            store.read("server", ID).token("access_token"),
            Some("access-zq3")
        );
        // ...until something is saved for the new one.
        store
            .update("server", other, None, |credential| {
                assert!(credential.is_empty());
                credential.client_secret = Some("new-secret".into());
            })
            .unwrap();
        assert!(store.read("server", ID).is_empty());
        let now = store.read("server", other);
        assert_eq!(now.client_secret.as_deref(), Some("new-secret"));
        assert!(now.tokens.is_none() && now.client_information.is_none());
        // An entry that holds nothing any more is not kept.
        store
            .update("server", other, None, |credential| {
                credential.client_secret = None
            })
            .unwrap();
        assert!(store.names().is_empty());
    }

    #[test]
    fn a_deletion_raises_the_generation_and_an_older_writer_is_refused() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        filled(&store, "server", ID);
        let generation = store.generation("server");
        assert_eq!(generation, 0);
        // A flow reads the generation, then the server is deleted.
        store.remove("server").unwrap();
        assert_eq!(store.generation("server"), 1);
        assert!(store.read("server", ID).is_empty());
        let late = store.update("server", ID, Some(generation), |credential| {
            credential.tokens = Some(object(
                json!({"access_token": "late", "token_type": "Bearer"}),
            ));
        });
        assert_eq!(late.unwrap_err(), CHANGED);
        assert!(store.names().is_empty());
        // Its invalidations do nothing either.
        filled(&store, "server", ID);
        for scope in [Scope::All, Scope::Tokens, Scope::Client, Scope::Verifier] {
            store.invalidate("server", ID, generation, scope).unwrap();
        }
        assert_eq!(
            store.read("server", ID).token("access_token"),
            Some("access-zq3")
        );
        assert_eq!(store.generation("server"), 1);
        // A writer of the current generation goes through; deleting an
        // entry that is not there still counts.
        store
            .update("server", ID, Some(1), |credential| {
                credential.code_verifier = None
            })
            .unwrap();
        store.remove("nothing").unwrap();
        assert_eq!(store.generation("nothing"), 1);
        assert!(!dir.file(CLEANUP_FILE_NAME).exists());
    }

    #[test]
    fn each_scope_removes_its_part_only() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        filled(&store, "server", ID);
        store.invalidate("server", ID, 0, Scope::Discovery).unwrap();
        assert!(!store.read("server", ID).is_empty());
        store.invalidate("server", ID, 0, Scope::Verifier).unwrap();
        let credential = store.read("server", ID);
        assert!(credential.code_verifier.is_none() && credential.tokens.is_some());
        store.invalidate("server", ID, 0, Scope::Tokens).unwrap();
        let credential = store.read("server", ID);
        assert!(credential.tokens.is_none() && credential.client_information.is_some());
        store.invalidate("server", ID, 0, Scope::Client).unwrap();
        let credential = store.read("server", ID);
        assert!(credential.client_information.is_none());
        assert_eq!(
            credential.client_secret.as_deref(),
            Some("typed-secret-zq6")
        );
        assert_eq!(store.generation("server"), 0);
        store.invalidate("server", ID, 0, Scope::All).unwrap();
        assert!(store.names().is_empty());
        assert_eq!(store.generation("server"), 1);
    }

    #[test]
    fn a_deletion_that_cannot_be_written_is_done_at_the_next_start() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        filled(&store, "gone", ID);
        filled(&store, "kept", ID);
        let sealed = fs::read(dir.file(FILE_NAME)).unwrap();
        drop(store);

        // The file cannot be replaced: a folder is in its way.
        fs::remove_file(dir.file(FILE_NAME)).unwrap();
        fs::create_dir(dir.file(FILE_NAME)).unwrap();
        let store = Credentials::open(&dir.0);
        assert_eq!(
            store
                .update("x", ID, None, |c| c.client_secret = Some("s".into()))
                .unwrap_err(),
            BLOCKED
        );
        assert!(store.names().is_empty());
        drop(store);

        // The entry is deleted in memory, the file still has it.
        fs::remove_dir(dir.file(FILE_NAME)).unwrap();
        fs::write(dir.file(FILE_NAME), &sealed).unwrap();
        let store = Credentials::open(&dir.0);
        fs::remove_file(dir.file(FILE_NAME)).unwrap();
        fs::create_dir(dir.file(FILE_NAME)).unwrap();
        assert!(store.remove("gone").is_err());
        assert!(store.read("gone", ID).is_empty());
        assert_eq!(store.generation("gone"), 1);
        let list: Value =
            serde_json::from_slice(&fs::read(dir.file(CLEANUP_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(list, json!({"servers": ["gone"]}));
        drop(store);

        // The next start finds the old file and finishes the deletion.
        fs::remove_dir(dir.file(FILE_NAME)).unwrap();
        fs::write(dir.file(FILE_NAME), &sealed).unwrap();
        let store = Credentials::open(&dir.0);
        assert_eq!(store.names(), ["kept"]);
        assert!(!dir.file(CLEANUP_FILE_NAME).exists());
        drop(store);
        assert_eq!(Credentials::open(&dir.0).names(), ["kept"]);
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_kept_aside() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.0.join("ai")).unwrap();
        fs::write(dir.file(FILE_NAME), b"not sealed by this user").unwrap();
        let store = Credentials::open(&dir.0);
        assert!(store.names().is_empty());
        let kept: Vec<String> = fs::read_dir(dir.0.join("ai"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept.len(), 1);
        assert!(
            kept[0].starts_with("mcp-credentials.dpapi.corrupt-"),
            "{kept:?}"
        );
        // The store works on with a new file.
        filled(&store, "server", ID);
        assert_eq!(Credentials::open(&dir.0).names(), ["server"]);
    }

    #[test]
    fn optimistic_cas_detects_concurrent_token_updates_and_blocks_lost_update() {
        let dir = TestDir::new();
        let store = Credentials::open(&dir.0);
        filled(&store, "server", ID);
        let gen = store.generation("server");
        let (cred_a, rev_a) = store.read_with_revision("server", ID);
        let (_cred_b, rev_b) = store.read_with_revision("server", ID);
        assert_eq!(cred_a.token("access_token"), Some("access-zq3"));
        assert_eq!(rev_a, rev_b);

        // Writer A refreshes tokens first and advances the revision.
        let next_rev = store
            .update_cas("server", ID, Some(gen), rev_a, |credential| {
                credential.tokens = Some(object(json!({
                    "access_token": "fresh-token-a",
                    "token_type": "Bearer",
                    "refresh_token": "refresh-token-a"
                })));
            })
            .unwrap();
        assert_eq!(next_rev, rev_a + 1);
        assert_eq!(store.revision("server"), next_rev);

        // Writer B attempts to write with stale `rev_b`: must be rejected so
        // `fresh-token-a` is never overwritten!
        let conflict = store.update_cas("server", ID, Some(gen), rev_b, |credential| {
            credential.tokens = Some(object(json!({
                "access_token": "stale-token-b",
                "token_type": "Bearer"
            })));
        });
        assert_eq!(conflict.unwrap_err(), CHANGED);
        assert_eq!(
            store.read("server", ID).token("access_token"),
            Some("fresh-token-a")
        );

        // Re-reading with `next_rev` succeeds cleanly.
        let rev_after = store
            .update_cas("server", ID, Some(gen), next_rev, |credential| {
                credential.tokens = Some(object(json!({
                    "access_token": "fresh-token-c",
                    "token_type": "Bearer"
                })));
            })
            .unwrap();
        assert_eq!(rev_after, next_rev + 1);
        assert_eq!(
            store.read("server", ID).token("access_token"),
            Some("fresh-token-c")
        );

        // `Debug` on `Credential` must never expose tokens, PKCE verifier or client secrets.
        let cred = store.read("server", ID);
        let debug_repr = format!("{cred:?}");
        assert!(!debug_repr.contains("fresh-token-c"), "{debug_repr}");
        assert!(!debug_repr.contains("zq2"), "{debug_repr}");
        assert!(!debug_repr.contains("zq5"), "{debug_repr}");
        assert!(!debug_repr.contains("zq6"), "{debug_repr}");
    }
}
