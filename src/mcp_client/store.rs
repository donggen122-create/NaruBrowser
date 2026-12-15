//! The MCP servers of the profile and the tools they offered (the
//! specification, 1.1 to 1.4), on disk.
//!
//! Server configurations are stored in `mcp` workspace settings: `servers`
//! (name → server) and `inventories` (name → the tools of the last
//! inspection that worked). Naru has no accounts: a profile is one, and the
//! same two maps are `<profile>\naru\ai\mcp-servers.json`, written with the
//! same atomic replace as the AI workspace. A file that cannot be
//! understood is moved aside as `mcp-servers.json.corrupt-<unix ms>` and the
//! store starts empty.
//!
//! By design, the values of environment
//! variables and headers are not in that file. It names them only; the
//! values are in `mcp-secrets.dpapi` next to it, sealed with DPAPI for this
//! Windows user.
//!
//! The file of the earlier store (a list of servers with ids) is read once
//! and written back in this form.

use super::{
    credentials::write_file,
    model::{sanitize_name, secure_url, unique_name, valid_name, Auth, Server, Transport, Values},
    zeroize::SecretBytes,
    Tool,
};
use crate::ai::credentials::protect;
use serde::{de::MapAccess, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use url::Url;

const VERSION: u32 = 2;
pub(super) const FILE_NAME: &str = "mcp-servers.json";
pub(super) const VALUES_FILE_NAME: &str = "mcp-secrets.dpapi";
/// The tools are cached with their whole input schemas.
const MAX_FILE_BYTES: usize = 256 * 1024 * 1024;
const MAX_VALUES_FILE_BYTES: usize = 64 * 1024 * 1024;

pub(super) const NOT_FOUND: &str = "MCP 서버를 찾을 수 없습니다. 목록을 새로 고쳐 주세요.";
const CORRUPT: &str = "MCP 서버 파일이 손상되어 빈 목록으로 시작합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "MCP 서버 파일이 손상되어 빈 목록으로 시작합니다. 원본을 옮기지 못해 새 서버를 저장하지 않습니다.";
const UNREADABLE: &str =
    "MCP 서버 파일을 읽지 못해 빈 목록으로 시작합니다. 원본을 보존하며 새 서버를 저장하지 않습니다.";
const VALUES_LOST: &str =
    "MCP 서버의 비밀값 파일을 열지 못했습니다. 원본은 따로 보존했습니다. 환경 변수와 헤더 값을 다시 입력해 주세요.";
const VALUES_BLOCKED: &str =
    "MCP 서버의 비밀값 파일을 열지 못했고 원본도 옮기지 못했습니다. 비밀값은 저장하지 않습니다.";

/// The tools of the last inspection of a server that worked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Inventory {
    pub tools: Vec<Tool>,
    #[serde(rename = "refreshedAt")]
    pub refreshed_at_ms: u64,
}

/// Everything the two files hold.
#[derive(Clone, Default)]
struct Data {
    /// In the order they were added.
    servers: Vec<(String, Server)>,
    inventories: BTreeMap<String, Arc<Inventory>>,
    values: BTreeMap<String, Values>,
}

impl Data {
    fn position(&self, name: &str) -> Option<usize> {
        self.servers.iter().position(|(known, _)| known == name)
    }

    /// Makes the names and the values agree: a name without a value is not
    /// a setting, and a value without a server is dropped.
    fn reconcile(&mut self) {
        let mut kept = BTreeMap::new();
        for (name, server) in &mut self.servers {
            let mut stored = self.values.remove(name).unwrap_or_default();
            match server.value_names_mut() {
                Some(names) => {
                    names.retain(|value| stored.contains_key(value));
                    stored.retain(|value, _| names.contains(value));
                }
                None => stored.clear(),
            }
            if !stored.is_empty() {
                kept.insert(name.clone(), stored);
            }
        }
        self.values = kept;
        let servers = &self.servers;
        self.inventories
            .retain(|name, _| servers.iter().any(|(known, _)| known == name));
    }
}

pub(super) struct Store {
    directory: PathBuf,
    data: Data,
    error: Option<String>,
    /// The servers file could not be read or moved aside: it is never
    /// replaced, so nothing is saved until the next start.
    blocked: bool,
    /// The same for the sealed file: no value is saved.
    values_blocked: bool,
}

enum ReadFault {
    Io,
    Corrupt,
}

impl Store {
    /// Loads the servers below `data_dir` (`<profile>\naru`). Missing files
    /// are an empty store. Nothing is run or asked.
    pub(super) fn load(data_dir: &Path) -> Self {
        let mut store = Self {
            directory: data_dir.join("ai"),
            data: Data::default(),
            error: None,
            blocked: false,
            values_blocked: false,
        };
        let path = store.directory.join(FILE_NAME);
        let mut loaded = Loaded::default();
        match read_file(&path, MAX_FILE_BYTES).and_then(|bytes| match bytes {
            Some(bytes) => parse(&bytes).map(Some).ok_or(ReadFault::Corrupt),
            None => Ok(None),
        }) {
            Ok(Some(parsed)) => loaded = parsed,
            Ok(None) => {}
            Err(ReadFault::Io) => {
                store.error = Some(UNREADABLE.into());
                store.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                if move_aside(&path, FILE_NAME) {
                    store.error = Some(CORRUPT.into());
                } else {
                    store.error = Some(CORRUPT_KEPT.into());
                    store.blocked = true;
                }
            }
        }
        let values_path = store.directory.join(VALUES_FILE_NAME);
        let mut raw_values = BTreeMap::new();
        match read_file(&values_path, MAX_VALUES_FILE_BYTES).and_then(|bytes| match bytes {
            Some(bytes) => open_values(&bytes).map(Some).ok_or(ReadFault::Corrupt),
            None => Ok(None),
        }) {
            Ok(Some(values)) => raw_values = values,
            Ok(None) => {}
            // Sealed for another Windows user, damaged, or unreadable.
            Err(fault) => {
                if matches!(fault, ReadFault::Corrupt) && move_aside(&values_path, VALUES_FILE_NAME)
                {
                    store.error.get_or_insert_with(|| VALUES_LOST.into());
                } else {
                    store.error.get_or_insert_with(|| VALUES_BLOCKED.into());
                    store.values_blocked = true;
                }
            }
        }
        store.data.servers = loaded.servers;
        store.data.inventories = loaded.inventories;
        match &loaded.legacy_ids {
            // The earlier store kept the values by the id of a server.
            Some(ids) => {
                for (name, id) in ids {
                    if let Some(values) = raw_values.get(id) {
                        store.data.values.insert(name.clone(), values.clone());
                    }
                }
            }
            None => store.data.values = raw_values.clone(),
        }
        store.data.reconcile();
        if loaded.legacy_ids.is_some() {
            store.finish_migration(&raw_values);
        }
        store
    }

    /// Writes what was read from the earlier store in the new form. Until
    /// the servers file is replaced, the sealed file still has the values
    /// by id, so an interrupted migration starts over without a loss.
    fn finish_migration(&mut self, legacy_values: &BTreeMap<String, Values>) {
        let mut both = legacy_values.clone();
        both.extend(self.data.values.clone());
        let written = (|| {
            if !self.data.values.is_empty() || !legacy_values.is_empty() {
                self.write_values(&both)?;
            }
            self.write_servers(&self.data)?;
            if !legacy_values.is_empty() {
                self.write_values(&self.data.values)?;
            }
            Ok::<(), String>(())
        })();
        if let Err(error) = written {
            self.error.get_or_insert(error);
        }
    }

    pub(super) fn servers(&self) -> &[(String, Server)] {
        &self.data.servers
    }

    pub(super) fn get(&self, name: &str) -> Option<&Server> {
        self.data
            .position(name)
            .map(|index| &self.data.servers[index].1)
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.data.position(name).is_some()
    }

    /// The values of the server's environment variables or headers.
    pub(super) fn values(&self, name: &str) -> Values {
        self.data.values.get(name).cloned().unwrap_or_default()
    }

    pub(super) fn inventory(&self, name: &str) -> Option<&Arc<Inventory>> {
        self.data.inventories.get(name)
    }

    /// What went wrong with the files, for the view.
    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Stores `server` as `name`, in the place of `previous` when that is a
    /// server. With `forget_tools` the cached tools of both names are
    /// dropped.
    pub(super) fn put(
        &mut self,
        previous: Option<&str>,
        name: &str,
        server: Server,
        values: Values,
        forget_tools: bool,
    ) -> Result<(), String> {
        let mut data = self.data.clone();
        let entry = (name.to_owned(), server);
        match previous.and_then(|previous| data.position(previous)) {
            Some(index) => {
                let (old, _) = std::mem::replace(&mut data.servers[index], entry);
                data.values.remove(&old);
                if old != name {
                    // The tools belong to a name.
                    data.inventories.remove(&old);
                }
            }
            None => data.servers.push(entry),
        }
        if forget_tools {
            data.inventories.remove(name);
        }
        data.values.remove(name);
        if !values.is_empty() {
            data.values.insert(name.to_owned(), values);
        }
        self.commit(data)
    }

    /// Removes the server, its values and its cached tools.
    pub(super) fn remove(&mut self, name: &str) -> Result<(), String> {
        let mut data = self.data.clone();
        let index = data.position(name).ok_or(NOT_FOUND)?;
        data.servers.remove(index);
        data.values.remove(name);
        data.inventories.remove(name);
        self.commit(data)
    }

    pub(super) fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<(), String> {
        let index = self.data.position(name).ok_or(NOT_FOUND)?;
        if self.data.servers[index].1.enabled == enabled {
            return Ok(());
        }
        let mut data = self.data.clone();
        data.servers[index].1.enabled = enabled;
        self.commit(data)
    }

    /// Caches the tools of an inspection that worked. They count even when
    /// they cannot be saved; the failure is left for the view.
    pub(super) fn set_inventory(&mut self, name: &str, tools: Vec<Tool>, now_ms: u64) {
        if !self.contains(name) {
            return;
        }
        self.data.inventories.insert(
            name.to_owned(),
            Arc::new(Inventory {
                tools,
                refreshed_at_ms: now_ms,
            }),
        );
        self.error = self.write_servers(&self.data).err();
    }

    /// The files are written before the change counts: the sealed values
    /// first, so a server never names a value that was not saved. On a
    /// failure nothing changes and the message is also left for the view.
    fn commit(&mut self, data: Data) -> Result<(), String> {
        let result = (|| {
            let values_changed = data.values != self.data.values;
            if values_changed {
                self.write_values(&data.values)?;
            }
            if let Err(error) = self.write_servers(&data) {
                if values_changed {
                    // Back to the values the kept servers file names.
                    let _ = self.write_values(&self.data.values);
                }
                return Err(error);
            }
            Ok(())
        })();
        match result {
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

    fn write_servers(&self, data: &Data) -> Result<(), String> {
        if self.blocked {
            return Err(self.error.clone().unwrap_or_else(|| UNREADABLE.to_owned()));
        }
        let bytes = encode(data).ok_or("MCP 서버 목록을 직렬화하지 못했습니다.")?;
        write_file(&self.directory, FILE_NAME, &bytes).map_err(|error| {
            format!("MCP 서버 목록을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
        })
    }

    fn write_values(&self, values: &BTreeMap<String, Values>) -> Result<(), String> {
        if self.blocked {
            return Err(self.error.clone().unwrap_or_else(|| UNREADABLE.to_owned()));
        }
        if self.values_blocked {
            return Err(VALUES_BLOCKED.into());
        }
        let plain = SecretBytes::new(
            serde_json::to_vec(&json!({"version": VERSION, "servers": values}))
                .map_err(|_| "MCP 서버의 비밀값을 직렬화하지 못했습니다.".to_owned())?,
        );
        let sealed = protect(plain.as_slice(), true)?;
        drop(plain);
        write_file(&self.directory, VALUES_FILE_NAME, &sealed).map_err(|error| {
            format!("MCP 서버의 비밀값을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
        })
    }
}

/// Moves a file that cannot be understood out of the way. An earlier
/// preserved file of the same name is never replaced.
fn move_aside(path: &Path, name: &str) -> bool {
    let aside = path.with_file_name(format!("{name}.corrupt-{}", super::unix_millis()));
    !aside.exists() && fs::rename(path, &aside).is_ok()
}

fn read_file(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, ReadFault> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFault::Io),
    };
    if !metadata.is_file() {
        // Not something this module wrote; it is left where it is.
        return Err(ReadFault::Io);
    }
    if metadata.len() > limit as u64 {
        return Err(ReadFault::Corrupt);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| ReadFault::Io)?;
    if bytes.len() > limit {
        return Err(ReadFault::Corrupt);
    }
    Ok(Some(bytes))
}

// ---------------------------------------------------------------- file form

fn server_json(server: &Server) -> Value {
    match &server.transport {
        Transport::Stdio {
            command,
            args,
            env_names,
        } => json!({"enabled": server.enabled, "transport": "stdio",
            "command": command, "args": args, "env_names": env_names}),
        Transport::Http { url, auth } => {
            let auth = match auth {
                Auth::Auto {
                    client_id: Some(id),
                } => json!({"type": "auto", "clientId": id}),
                Auth::Auto { client_id: None } => json!({"type": "auto"}),
                Auth::None => json!({"type": "none"}),
                Auth::Headers { names } => json!({"type": "headers", "header_names": names}),
            };
            json!({"enabled": server.enabled, "transport": "streamable-http",
                "url": url, "auth": auth})
        }
    }
}

/// The servers in their order, then the tools.
fn encode(data: &Data) -> Option<Vec<u8>> {
    let mut text = format!(r#"{{"version":{VERSION},"servers":{{"#);
    for (index, (name, server)) in data.servers.iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&serde_json::to_string(name).ok()?);
        text.push(':');
        text.push_str(&server_json(server).to_string());
    }
    text.push_str(r#"},"inventories":"#);
    let inventories: BTreeMap<&String, &Inventory> = data
        .inventories
        .iter()
        .map(|(name, inventory)| (name, inventory.as_ref()))
        .collect();
    text.push_str(&serde_json::to_string(&inventories).ok()?);
    text.push('}');
    Some(text.into_bytes())
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn read_auth(value: &Value) -> Option<Auth> {
    match value.get("type")?.as_str()? {
        "auto" => Some(Auth::Auto {
            client_id: value
                .get("clientId")
                .and_then(Value::as_str)
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty()),
        }),
        "none" => Some(Auth::None),
        "headers" => Some(Auth::Headers {
            names: string_list(value.get("header_names")),
        }),
        _ => None,
    }
}

/// A server of the file, read the forgiving way of the specification
/// (1.3): an entry with an address is an HTTP server, with OAuth unless it
/// has headers; an entry with a command is a stdio server; anything else
/// is no server.
fn read_server(value: &Value) -> Option<Server> {
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let enabled = object
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let kind = text("transport");
    let transport = if kind != Some("stdio") && text("url").is_some() {
        let url = text("url")?.trim();
        if !Url::parse(url).is_ok_and(|url| secure_url(&url)) {
            return None;
        }
        let auth = object.get("auth").and_then(read_auth).unwrap_or_else(|| {
            let names = string_list(object.get("header_names"));
            if names.is_empty() {
                Auth::Auto { client_id: None }
            } else {
                Auth::Headers { names }
            }
        });
        Transport::Http {
            url: url.to_owned(),
            auth,
        }
    } else {
        let command = text("command")?.trim();
        if command.is_empty() {
            return None;
        }
        Transport::Stdio {
            command: command.to_owned(),
            args: string_list(object.get("args")),
            env_names: string_list(object.get("env_names")),
        }
    };
    Some(Server { enabled, transport })
}

/// The entries of a JSON object in the order of the file.
#[derive(Default)]
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Entries;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a map of servers")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

#[derive(Deserialize)]
struct Probe {
    version: u32,
}

#[derive(Deserialize)]
struct FileV2 {
    #[serde(default)]
    servers: Entries,
    #[serde(default)]
    inventories: BTreeMap<String, Value>,
}

/// The file of the earlier store, as far as it still means something.
#[derive(Deserialize)]
struct FileV1 {
    servers: Vec<ServerV1>,
}

#[derive(Deserialize)]
struct ServerV1 {
    id: String,
    name: String,
    transport: TransportV1,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TransportV1 {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env_names: Vec<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        header_names: Vec<String>,
    },
}

#[derive(Default)]
struct Loaded {
    servers: Vec<(String, Server)>,
    inventories: BTreeMap<String, Arc<Inventory>>,
    /// Read from the earlier store: the id each server had, by its name.
    legacy_ids: Option<Vec<(String, String)>>,
}

fn parse(bytes: &[u8]) -> Option<Loaded> {
    let mut loaded = Loaded::default();
    match serde_json::from_slice::<Probe>(bytes).ok()?.version {
        1 => {
            let file: FileV1 = serde_json::from_slice(bytes).ok()?;
            let mut ids = Vec::new();
            for server in file.servers {
                // A name of the earlier store may have any characters; the
                // working folder and the last check have no place any more.
                let name = unique_name(&sanitize_name(&server.name), |name| {
                    loaded.servers.iter().any(|(taken, _)| taken == name)
                });
                let transport = match server.transport {
                    TransportV1::Stdio {
                        command,
                        args,
                        env_names,
                    } => Transport::Stdio {
                        command,
                        args,
                        env_names,
                    },
                    // A server with headers keeps them; one without is an
                    // OAuth server, as an address without a word is.
                    TransportV1::Http { url, header_names } => Transport::Http {
                        url,
                        auth: if header_names.is_empty() {
                            Auth::Auto { client_id: None }
                        } else {
                            Auth::Headers {
                                names: header_names,
                            }
                        },
                    },
                };
                ids.push((name.clone(), server.id));
                loaded.servers.push((
                    name,
                    Server {
                        enabled: server.enabled,
                        transport,
                    },
                ));
            }
            loaded.legacy_ids = Some(ids);
        }
        VERSION => {
            let file: FileV2 = serde_json::from_slice(bytes).ok()?;
            for (name, value) in file.servers.0 {
                let taken = loaded.servers.iter().any(|(known, _)| known == &name);
                if !valid_name(&name) || taken {
                    continue;
                }
                if let Some(server) = read_server(&value) {
                    loaded.servers.push((name, server));
                }
            }
            for (name, value) in file.inventories {
                if let Ok(inventory) = serde_json::from_value::<Inventory>(value) {
                    loaded.inventories.insert(name, Arc::new(inventory));
                }
            }
        }
        _ => return None,
    }
    Some(loaded)
}

#[derive(Deserialize)]
struct ValuesFile {
    version: u32,
    servers: BTreeMap<String, Values>,
}

fn open_values(sealed: &[u8]) -> Option<BTreeMap<String, Values>> {
    let plain = SecretBytes::new(protect(sealed, false).ok()?);
    let file: ValuesFile = serde_json::from_slice(plain.as_slice()).ok()?;
    drop(plain);
    matches!(file.version, 1 | VERSION).then_some(file.servers)
}

#[cfg(test)]
mod tests {
    use super::super::model::ServerInput;
    use super::*;
    use uuid::Uuid;

    pub(crate) struct TestDir(pub PathBuf);

    impl TestDir {
        pub(crate) fn new() -> Self {
            let path = std::env::temp_dir().join(format!("naru-mcp-store-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn load(&self) -> Store {
            Store::load(&self.0)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join("ai").join(name)
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join("ai"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn server(value: Value) -> (Server, Values) {
        serde_json::from_value::<ServerInput>(json!({"transport": value}))
            .unwrap()
            .normalize(true)
            .unwrap()
    }

    fn add(store: &mut Store, name: &str, value: Value) {
        let (server, values) = server(value);
        store.put(None, name, server, values, false).unwrap();
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    fn tool(name: &str) -> Tool {
        Tool {
            name: name.into(),
            title: Some(format!("{name} 제목")),
            description: None,
            input_schema: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
        }
    }

    const ENV_SECRET: &str = "naru-test-env-value-zzz";
    const HEADER_SECRET: &str = "Bearer naru-test-header-value";

    fn three_servers(store: &mut Store) {
        add(
            store,
            "Blender",
            json!({"kind": "stdio", "command_line": "uvx blender-mcp 'C:\\자료 폴더'",
                "env": {"API_KEY": ENV_SECRET, "MODE": "fast"}}),
        );
        add(
            store,
            "Granola",
            json!({"kind": "streamable-http", "url": "https://mcp.granola.ai/mcp",
                "auth": {"type": "auto", "client_id": "my-client"}}),
        );
        add(
            store,
            "api",
            json!({"kind": "streamable-http", "url": "https://api.example.com/mcp",
                "auth": {"type": "headers", "headers": {"Authorization": HEADER_SECRET}}}),
        );
    }

    #[test]
    fn servers_are_stored_by_name_with_the_names_of_their_values_only() {
        let dir = TestDir::new();
        let mut store = dir.load();
        assert!(store.servers().is_empty() && store.error().is_none());
        three_servers(&mut store);
        add(
            &mut store,
            "Figma",
            json!({"kind": "streamable-http", "url": "http://127.0.0.1:3845/mcp",
                "auth": {"type": "none"}}),
        );
        store.set_inventory(
            "Granola",
            vec![tool("search"), tool("fetch")],
            1_794_500_000_000,
        );

        // The file has the two maps of the specification, the servers in
        // the order they were added.
        let text = fs::read_to_string(dir.file(FILE_NAME)).unwrap();
        let order: Vec<usize> = ["\"Blender\":", "\"Granola\":", "\"api\":", "\"Figma\":"]
            .iter()
            .map(|name| text.find(name).unwrap())
            .collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
        let file: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            file,
            json!({"version": 2,
            "servers": {
                "Blender": {"enabled": true, "transport": "stdio", "command": "uvx",
                    "args": ["blender-mcp", "C:\\자료 폴더"], "env_names": ["API_KEY", "MODE"]},
                "Granola": {"enabled": true, "transport": "streamable-http",
                    "url": "https://mcp.granola.ai/mcp",
                    "auth": {"type": "auto", "clientId": "my-client"}},
                "api": {"enabled": true, "transport": "streamable-http",
                    "url": "https://api.example.com/mcp",
                    "auth": {"type": "headers", "header_names": ["Authorization"]}},
                "Figma": {"enabled": true, "transport": "streamable-http",
                    "url": "http://127.0.0.1:3845/mcp", "auth": {"type": "none"}},
            },
            "inventories": {"Granola": {"refreshedAt": 1_794_500_000_000u64, "tools": [
                {"name": "search", "title": "search 제목",
                 "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}},
                {"name": "fetch", "title": "fetch 제목",
                 "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}},
            ]}}})
        );

        // No value is in either file in plain text.
        let servers = fs::read(dir.file(FILE_NAME)).unwrap();
        let sealed = fs::read(dir.file(VALUES_FILE_NAME)).unwrap();
        for secret in [ENV_SECRET, HEADER_SECRET, "fast", "naru-test"] {
            assert!(!contains(&servers, secret), "{secret}");
            assert!(!contains(&sealed, secret), "{secret}");
        }
        assert!(contains(&servers, "API_KEY") && !contains(&sealed, "API_KEY"));
        // Only the sealed file knows them, by the name of the server.
        let opened = open_values(&sealed).unwrap();
        assert_eq!(opened["Blender"]["API_KEY"], ENV_SECRET);
        assert_eq!(opened["api"]["Authorization"], HEADER_SECRET);
        assert_eq!(opened.len(), 2);
        assert_eq!(dir.names(), [VALUES_FILE_NAME, FILE_NAME]);

        // A new start reads everything back, in the same order.
        let reloaded = dir.load();
        assert_eq!(reloaded.servers(), store.servers());
        assert_eq!(reloaded.values("Blender")["MODE"], "fast");
        assert_eq!(reloaded.values("api")["Authorization"], HEADER_SECRET);
        assert!(reloaded.values("Granola").is_empty());
        let inventory = reloaded.inventory("Granola").unwrap();
        assert_eq!(inventory.refreshed_at_ms, 1_794_500_000_000);
        assert_eq!(inventory.tools, [tool("search"), tool("fetch")]);
        assert!(reloaded.inventory("Blender").is_none());
        assert!(reloaded.error().is_none());
    }

    #[test]
    fn a_server_is_replaced_in_its_place_and_its_tools_follow_the_rules() {
        let dir = TestDir::new();
        let mut store = dir.load();
        three_servers(&mut store);
        for name in ["Blender", "Granola", "api"] {
            store.set_inventory(name, vec![tool("t")], 5);
        }
        // Tools of a server that is not there are not kept.
        store.set_inventory("nobody", vec![tool("t")], 5);
        assert!(store.inventory("nobody").is_none());

        // The same name, other settings: the place stays, the old values
        // go, and the caller says whether the tools are forgotten.
        let (changed, values) = server(json!({"kind": "stdio", "command_line": "node s.js",
            "env": {"OTHER": "v"}}));
        store
            .put(Some("Blender"), "Blender", changed, values, true)
            .unwrap();
        assert_eq!(store.servers()[0].0, "Blender");
        assert_eq!(
            store.get("Blender").unwrap().command_line().as_deref(),
            Some("node s.js")
        );
        assert_eq!(
            store.values("Blender"),
            Values::from([("OTHER".to_owned(), "v".to_owned())])
        );
        assert!(store.inventory("Blender").is_none());

        // Another name: the tools of the old name are gone with it.
        let (renamed, values) = server(json!({"kind": "streamable-http",
            "url": "https://mcp.granola.ai/mcp"}));
        store
            .put(Some("Granola"), "Notes", renamed, values, false)
            .unwrap();
        let names: Vec<&str> = store
            .servers()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["Blender", "Notes", "api"]);
        assert!(store.inventory("Granola").is_none() && store.inventory("Notes").is_none());
        assert!(!store.contains("Granola"));

        // Switching a server keeps everything else.
        store.set_enabled("api", false).unwrap();
        assert!(!store.get("api").unwrap().enabled);
        assert!(store.inventory("api").is_some());
        assert_eq!(store.set_enabled("nobody", true).unwrap_err(), NOT_FOUND);

        store.remove("api").unwrap();
        assert_eq!(store.remove("api").unwrap_err(), NOT_FOUND);
        let reloaded = dir.load();
        assert_eq!(reloaded.servers(), store.servers());
        assert!(reloaded.values("api").is_empty() && reloaded.inventory("api").is_none());
        assert_eq!(
            open_values(&fs::read(dir.file(VALUES_FILE_NAME)).unwrap())
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_file_is_read_the_forgiving_way() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.0.join("ai")).unwrap();
        // Written by hand: the order of the servers is the order of the
        // file, not that of their names.
        //
        // - A name outside the rule is dropped ("bad name", "파일").
        // - The earlier shapes: an address is an OAuth server ("plain")
        //   unless it has headers ("keyed"); a command is a stdio server
        //   ("local").
        // - Neither is no server ("empty", "blank"), and so is an address
        //   Naru would not talk to ("insecure").
        let file = r#"{"version": 2, "servers": {
            "bad name": {"transport": "stdio", "command": "x"},
            "파일": {"transport": "stdio", "command": "x"},
            "plain": {"url": " https://mcp.example.com/mcp "},
            "keyed": {"url": "https://mcp.example.com/mcp", "header_names": ["X-Key"],
                "enabled": false},
            "local": {"command": " npx ", "args": ["-y", 3, "server"]},
            "explicit": {"transport": "streamable-http", "url": "http://localhost:1/mcp",
                "auth": {"type": "none"}, "unknown": true},
            "empty": {"enabled": true},
            "insecure": {"url": "http://example.com/mcp"},
            "blank": {"command": "  "}
        }, "inventories": {
            "plain": {"tools": [{"name": "a", "inputSchema": {}}], "refreshedAt": 7},
            "local": {"tools": "broken"},
            "gone": {"tools": [], "refreshedAt": 1}
        }}"#;
        fs::write(dir.file(FILE_NAME), file).unwrap();
        let store = dir.load();
        assert!(store.error().is_none());
        let names: Vec<&str> = store
            .servers()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["plain", "keyed", "local", "explicit"]);
        let plain = store.get("plain").unwrap();
        assert!(plain.is_oauth() && plain.enabled);
        assert_eq!(plain.url(), Some("https://mcp.example.com/mcp"));
        // The header has no value in the sealed file: it is no setting.
        let keyed = store.get("keyed").unwrap();
        assert!(!keyed.is_oauth() && !keyed.enabled);
        assert!(keyed.value_names().is_empty());
        assert_eq!(
            store.get("local").unwrap().transport,
            Transport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "server".into()],
                env_names: Vec::new(),
            }
        );
        assert!(!store.get("explicit").unwrap().is_oauth());
        assert_eq!(store.inventory("plain").unwrap().tools[0].name, "a");
        assert!(store.inventory("local").is_none() && store.inventory("gone").is_none());
    }

    #[test]
    fn the_file_of_the_earlier_store_is_read_once_and_written_in_the_new_form() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.0.join("ai")).unwrap();
        let (first, second, third, fourth) = (
            format!("mcp_{}", "a".repeat(32)),
            format!("mcp_{}", "b".repeat(32)),
            format!("mcp_{}", "c".repeat(32)),
            format!("mcp_{}", "d".repeat(32)),
        );
        let old = json!({"version": 1, "servers": [
            {"id": first, "name": "파일 서버", "enabled": true, "created_at_ms": 1,
             "updated_at_ms": 2, "last_check": {"status": "ok", "at_ms": 3, "server_name": "x",
                "server_version": "1", "protocol": "2025-06-18", "tools": [], "stderr_tail": ""},
             "transport": {"kind": "stdio", "command": "C:\\Program Files\\nodejs\\npx.cmd",
                "args": ["-y", "server"], "cwd": "C:\\work", "env_names": ["API_KEY"]}},
            {"id": second, "name": "my web/api", "enabled": false, "created_at_ms": 1,
             "updated_at_ms": 2, "last_check": null,
             "transport": {"kind": "http", "url": "https://mcp.example.com/mcp",
                "header_names": ["Authorization"]}},
            {"id": third, "name": "my web api", "enabled": true, "created_at_ms": 1,
             "updated_at_ms": 2, "last_check": null,
             "transport": {"kind": "http", "url": "http://localhost:3000/mcp",
                "header_names": []}},
            {"id": fourth, "name": "서버", "enabled": true, "created_at_ms": 1,
             "updated_at_ms": 2, "last_check": null,
             "transport": {"kind": "stdio", "command": "uvx", "args": [], "cwd": null,
                "env_names": []}},
        ]});
        fs::write(dir.file(FILE_NAME), old.to_string()).unwrap();
        let old_values = json!({"version": 1, "servers": {
            first.clone(): {"API_KEY": ENV_SECRET}, second.clone(): {"Authorization": HEADER_SECRET}}});
        fs::write(
            dir.file(VALUES_FILE_NAME),
            protect(old_values.to_string().as_bytes(), true).unwrap(),
        )
        .unwrap();

        let store = dir.load();
        assert!(store.error().is_none(), "{:?}", store.error());
        let names: Vec<&str> = store
            .servers()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        // Names by the rule; the same name twice gets a number.
        assert_eq!(names, ["server", "my_web_api", "my_web_api_2", "server_2"]);
        // The command stays one program, the working folder is gone.
        assert_eq!(
            store.get("server").unwrap().transport,
            Transport::Stdio {
                command: "C:\\Program Files\\nodejs\\npx.cmd".into(),
                args: vec!["-y".into(), "server".into()],
                env_names: vec!["API_KEY".into()],
            }
        );
        assert_eq!(store.values("server")["API_KEY"], ENV_SECRET);
        // A server with headers keeps them, one without is an OAuth server.
        let keyed = store.get("my_web_api").unwrap();
        assert!(!keyed.is_oauth() && !keyed.enabled);
        assert_eq!(keyed.value_names(), ["Authorization"]);
        assert_eq!(store.values("my_web_api")["Authorization"], HEADER_SECRET);
        assert!(store.get("my_web_api_2").unwrap().is_oauth());
        assert!(store
            .servers()
            .iter()
            .all(|(name, _)| store.inventory(name).is_none()));

        // The files are in the new form now, the values by name.
        let file: Value = serde_json::from_slice(&fs::read(dir.file(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(file["version"], 2);
        assert_eq!(
            file["servers"]["server"]["command"],
            "C:\\Program Files\\nodejs\\npx.cmd"
        );
        assert!(file["servers"]["server"].get("cwd").is_none());
        assert!(!file.to_string().contains("mcp_aaaa"));
        let sealed = fs::read(dir.file(VALUES_FILE_NAME)).unwrap();
        assert!(!contains(&sealed, ENV_SECRET));
        let values = open_values(&sealed).unwrap();
        assert_eq!(
            values.keys().map(String::as_str).collect::<Vec<_>>(),
            ["my_web_api", "server"]
        );
        // The next start reads the new form and changes nothing.
        let before = fs::read(dir.file(FILE_NAME)).unwrap();
        let again = dir.load();
        assert_eq!(again.servers(), store.servers());
        assert_eq!(again.values("server")["API_KEY"], ENV_SECRET);
        assert_eq!(fs::read(dir.file(FILE_NAME)).unwrap(), before);
        assert_eq!(dir.names(), [VALUES_FILE_NAME, FILE_NAME]);
    }

    #[test]
    fn a_migration_that_was_interrupted_starts_over_without_losing_values() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.0.join("ai")).unwrap();
        let id = format!("mcp_{}", "e".repeat(32));
        let old = json!({"version": 1, "servers": [
            {"id": id, "name": "web", "enabled": true, "created_at_ms": 1, "updated_at_ms": 2,
             "last_check": null, "transport": {"kind": "http",
                "url": "https://mcp.example.com/mcp", "header_names": ["Authorization"]}}]});
        fs::write(dir.file(FILE_NAME), old.to_string()).unwrap();
        // The sealed file was already written with both keys when the
        // servers file was not replaced yet.
        let both = json!({"version": 2, "servers": {
            id.clone(): {"Authorization": HEADER_SECRET}, "web": {"Authorization": HEADER_SECRET}}});
        fs::write(
            dir.file(VALUES_FILE_NAME),
            protect(both.to_string().as_bytes(), true).unwrap(),
        )
        .unwrap();
        let store = dir.load();
        assert_eq!(store.values("web")["Authorization"], HEADER_SECRET);
        let values = open_values(&fs::read(dir.file(VALUES_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(
            values.keys().map(String::as_str).collect::<Vec<_>>(),
            ["web"]
        );
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_kept_aside() {
        let dir = TestDir::new();
        fs::create_dir_all(dir.0.join("ai")).unwrap();
        for broken in [
            "not json",
            r#"{"version":9,"servers":{}}"#,
            r#"{"servers":{}}"#,
        ] {
            fs::write(dir.file(FILE_NAME), broken).unwrap();
            let mut store = dir.load();
            assert_eq!(store.error(), Some(CORRUPT), "{broken}");
            assert!(store.servers().is_empty());
            assert!(!dir.file(FILE_NAME).exists());
            // The store works on with a new file.
            add(
                &mut store,
                "a",
                json!({"kind": "stdio", "command_line": "x"}),
            );
            assert!(store.error().is_none());
            fs::remove_file(dir.file(FILE_NAME)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let kept = dir
            .names()
            .iter()
            .filter(|name| name.starts_with("mcp-servers.json.corrupt-"))
            .count();
        assert_eq!(kept, 3);

        // Values sealed for somebody else: the servers stay, their values
        // are gone and have to be typed again.
        let dir = TestDir::new();
        let mut store = dir.load();
        three_servers(&mut store);
        fs::write(dir.file(VALUES_FILE_NAME), b"not sealed").unwrap();
        let store = dir.load();
        assert_eq!(store.error(), Some(VALUES_LOST));
        assert_eq!(store.servers().len(), 3);
        assert!(store.get("Blender").unwrap().value_names().is_empty());
        assert!(store.get("api").unwrap().value_names().is_empty());
        assert!(dir
            .names()
            .iter()
            .any(|name| name.starts_with("mcp-secrets.dpapi.corrupt-")));
    }

    #[test]
    fn a_file_that_cannot_be_replaced_blocks_saving_and_is_preserved() {
        let dir = TestDir::new();
        // A folder where the file belongs: nothing this module wrote.
        fs::create_dir_all(dir.file(FILE_NAME)).unwrap();
        let mut store = dir.load();
        assert_eq!(store.error(), Some(UNREADABLE));
        let (new, values) = server(json!({"kind": "stdio", "command_line": "x",
            "env": {"A": "value"}}));
        assert_eq!(
            store.put(None, "a", new, values, false).unwrap_err(),
            UNREADABLE
        );
        assert!(store.servers().is_empty());
        assert!(dir.file(FILE_NAME).is_dir());
        assert!(!dir.file(VALUES_FILE_NAME).exists());

        // A save that fails half way leaves both files as they were.
        let dir = TestDir::new();
        let mut store = dir.load();
        three_servers(&mut store);
        let before = fs::read(dir.file(VALUES_FILE_NAME)).unwrap();
        fs::remove_file(dir.file(FILE_NAME)).unwrap();
        fs::create_dir(dir.file(FILE_NAME)).unwrap();
        let (new, values) = server(json!({"kind": "stdio", "command_line": "x",
            "env": {"A": "value"}}));
        let error = store.put(None, "a", new, values, false).unwrap_err();
        assert!(
            error.starts_with("MCP 서버 목록을 저장하지 못했습니다."),
            "{error}"
        );
        assert_eq!(store.error(), Some(error.as_str()));
        assert_eq!(store.servers().len(), 3);
        let after = open_values(&fs::read(dir.file(VALUES_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(after, open_values(&before).unwrap());
        // Tools are shown even when they cannot be saved.
        store.set_inventory("Granola", vec![tool("t")], 9);
        assert!(store.inventory("Granola").is_some());
        assert!(store.error().is_some());
    }
}
