//! Durable, explicit cloud-copy transfers for one ordinary Windows profile.

mod delivery;
mod wire;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{ai::credentials, device_service};
use delivery::Attempt;
use wire::{parse_job_id, Input, MAX_VALUE_BYTES, SHORTCUTS_TITLE};

const FILE: &str = "bookmark-outbox.dpapi";
const MAX_JOBS: usize = 24;
const MAX_REMOVED: usize = 48;
const MAX_FILE_BYTES: usize = MAX_JOBS * (MAX_VALUE_BYTES + 2_048) + 16_384;
const FIRST_DELAY: Duration = Duration::from_secs(2);
const MAX_DELAY: Duration = Duration::from_secs(60);
const INVALID: &str = "동기화 전송 요청을 확인하세요.";
const STORAGE: &str = "동기화 전송 대기열을 읽거나 저장하지 못했습니다.";
const IN_FLIGHT: &str = "전송 중인 항목은 전송 결과를 확인한 뒤 제거할 수 있습니다.";
const DUPLICATE: &str = "같은 서버 사본을 대상으로 대기 중인 전송이 있습니다.";
const CAPACITY: &str = "전송 대기열에 항목이 24개 있습니다. 완료한 항목을 지운 뒤 추가하세요.";

type Profiles = Mutex<BTreeMap<PathBuf, Arc<Outbox>>>;
static PROFILES: OnceLock<Profiles> = OnceLock::new();

pub fn start(profile: &Path) {
    if !profile.join("naru").join(FILE).is_file() {
        return;
    }
    let Ok(queue) = profile_queue(profile) else {
        return;
    };
    let Ok(mut runtime) = queue.runtime.lock() else {
        return;
    };
    queue.start_workers(&mut runtime);
}

pub fn handle(profile: &Path, bytes: &[u8]) -> Result<Value, String> {
    let request = Input::parse(bytes)?;
    let queue = profile_queue(profile)?;
    let mut runtime = queue.runtime.lock().map_err(|_| STORAGE)?;
    match request {
        Input::List { .. } => {}
        Input::Enqueue {
            job_id,
            endpoint,
            account_id,
            object_id,
            token,
            action,
            scope,
            expected_version,
            value,
            ..
        } => {
            if endpoint.len() > 512 {
                return Err(INVALID.into());
            }
            let target = Target {
                endpoint: device_service::endpoint(&endpoint)?
                    .origin()
                    .ascii_serialization(),
                account_id,
                object_id,
            };
            let token = if token.starts_with("saved:") {
                device_service::credential::resolve(profile, &target.endpoint, &target.account_id, &token)?
            } else {
                token
            };
            let job = Job {
                job_id: parse_job_id(&job_id)?,
                target,
                token_hash: token_hash(&token),
                token: Some(token),
                action,
                scope,
                expected_version,
                title: value
                    .as_ref()
                    .and_then(|value| scope.title(value))
                    .map(str::to_owned),
                value_hash: value_hash(value.as_ref()),
                value,
                state: State::Pending,
            };
            if !job.valid() {
                return Err(INVALID.into());
            }
            queue.enqueue(&mut runtime, job)?;
        }
        Input::Retry { job_id, .. } => {
            let id = parse_job_id(&job_id)?;
            if !runtime
                .snapshot
                .jobs
                .iter()
                .any(|job| job.job_id == id && job.state == State::Pending)
            {
                return Err(INVALID.into());
            }
            if let Some(worker) = runtime.workers.get_mut(&id) {
                if !worker.in_flight {
                    worker.retry_now = true;
                }
            }
            queue.wake.notify_all();
        }
        Input::Remove { job_id, .. } => {
            let id = parse_job_id(&job_id)?;
            queue.remove(&mut runtime, &id)?;
        }
    }
    queue.start_workers(&mut runtime);
    Ok(runtime.view())
}

fn profile_queue(profile: &Path) -> Result<Arc<Outbox>, String> {
    let path = profile.canonicalize().map_err(|_| STORAGE)?;
    let mut profiles = PROFILES
        .get_or_init(Profiles::default)
        .lock()
        .map_err(|_| STORAGE)?;
    if let Some(queue) = profiles.get(&path) {
        return Ok(Arc::clone(queue));
    }
    let queue = Arc::new(Outbox::open(&path)?);
    profiles.insert(path, Arc::clone(&queue));
    Ok(queue)
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Upload,
    Delete,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    #[default]
    #[serde(skip_deserializing)]
    Bookmark,
    TabGroup,
    Shortcuts,
}

impl Scope {
    fn is_bookmark(&self) -> bool {
        *self == Self::Bookmark
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pending,
    Sent,
    Conflict,
    Unauthorized,
    Failed,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    endpoint: String,
    account_id: String,
    object_id: String,
}

impl Target {
    fn valid(&self) -> bool {
        self.endpoint.len() <= 512
            && device_service::endpoint(&self.endpoint)
                .is_ok_and(|url| url.origin().ascii_serialization() == self.endpoint)
            && device_service::valid_id(&self.account_id)
            && device_service::valid_id(&self.object_id)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    job_id: String,
    target: Target,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    token_hash: [u8; 32],
    action: Action,
    #[serde(default, skip_serializing_if = "Scope::is_bookmark")]
    scope: Scope,
    expected_version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    value_hash: [u8; 32],
    #[serde(
        default,
        deserialize_with = "wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    value: Option<Value>,
    state: State,
}

impl Job {
    fn valid(&self) -> bool {
        let pending = self.state == State::Pending;
        is_canonical_job_id(&self.job_id)
            && self.target.valid()
            && self.scope.valid_object_id(&self.target.object_id)
            && if pending {
                self.token.as_ref().is_some_and(|token| {
                    device_service::valid_device_token(token)
                        && token_hash(token) == self.token_hash
                })
            } else {
                self.token.is_none() && self.value.is_none()
            }
            && match self.action {
                Action::Upload => {
                    self.title
                        .as_deref()
                        .is_some_and(|title| self.scope.valid_title(title))
                        && (!pending
                            || self.value.as_ref().is_some_and(|value| {
                                self.scope.valid_value(value)
                                    && self.scope.title(value) == self.title.as_deref()
                                    && value_hash(Some(value)) == self.value_hash
                            }))
                }
                Action::Delete => {
                    self.expected_version > 0
                        && self.title.is_none()
                        && self.value.is_none()
                        && self.value_hash == value_hash(None)
                }
            }
    }

    fn same_request(&self, other: &Self) -> bool {
        self.target == other.target
            && self.action == other.action
            && self.scope == other.scope
            && self.expected_version == other.expected_version
            && self.value_hash == other.value_hash
            && self.token_hash == other.token_hash
    }

    fn resource(&self) -> (&str, &str, Option<&str>) {
        let object_id = (self.scope != Scope::Shortcuts).then_some(self.target.object_id.as_str());
        (&self.target.endpoint, &self.target.account_id, object_id)
    }

    fn view(&self, in_flight: bool) -> Value {
        let mut job = json!({
            "job_id": self.job_id,
            "endpoint": self.target.endpoint,
            "account_id": self.target.account_id,
            "object_id": self.target.object_id,
            "action": self.action,
            "expected_version": self.expected_version,
            "state": if in_flight { json!("sending") } else { json!(self.state) },
        });
        if let Some(title) = self
            .title
            .as_deref()
            .or_else(|| (self.scope == Scope::Shortcuts).then_some(SHORTCUTS_TITLE))
        {
            job["title"] = json!(title);
        }
        if !self.scope.is_bookmark() {
            job["scope"] = json!(self.scope);
        }
        job
    }
}

fn is_canonical_job_id(id: &str) -> bool {
    parse_job_id(id).is_ok_and(|parsed| parsed == id)
}

fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn value_hash(value: Option<&Value>) -> [u8; 32] {
    let mut canonical = value.cloned().unwrap_or(Value::Null);
    canonical.sort_all_objects();
    Sha256::digest(canonical.to_string().as_bytes()).into()
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    jobs: Vec<Job>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
}

impl Snapshot {
    fn valid(&self) -> bool {
        let mut ids = BTreeSet::new();
        let mut pending_targets = BTreeSet::new();
        self.jobs.len() <= MAX_JOBS
            && self.removed.len() <= MAX_REMOVED
            && self
                .removed
                .iter()
                .all(|id| is_canonical_job_id(id) && ids.insert(id))
            && self.jobs.iter().all(|job| {
                job.valid()
                    && ids.insert(&job.job_id)
                    && (job.state != State::Pending || pending_targets.insert(job.resource()))
            })
    }
}

#[derive(Default)]
struct Worker {
    in_flight: bool,
    retry_now: bool,
}

#[derive(Default)]
struct Runtime {
    snapshot: Snapshot,
    workers: BTreeMap<String, Worker>,
}

impl Runtime {
    fn view(&self) -> Value {
        let jobs: Vec<_> = self
            .snapshot
            .jobs
            .iter()
            .map(|job| {
                job.view(
                    self.workers
                        .get(&job.job_id)
                        .is_some_and(|worker| worker.in_flight),
                )
            })
            .collect();
        json!({"ok": true, "jobs": jobs})
    }
}

struct Outbox {
    path: PathBuf,
    _store_lock: File,
    runtime: Mutex<Runtime>,
    wake: Condvar,
}

impl Outbox {
    fn open(profile: &Path) -> Result<Self, String> {
        let dir = profile.join("naru");
        fs::create_dir_all(&dir).map_err(|_| STORAGE)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("bookmark-outbox.lock"))
            .map_err(|_| STORAGE)?;
        lock.try_lock().map_err(|_| STORAGE)?;
        let path = dir.join(FILE);
        let snapshot = load(&path)?;
        Ok(Self {
            path,
            _store_lock: lock,
            runtime: Mutex::new(Runtime {
                snapshot,
                ..Runtime::default()
            }),
            wake: Condvar::new(),
        })
    }

    fn save(&self, runtime: &mut Runtime, next: Snapshot) -> Result<(), String> {
        credentials::save(&self.path, &next).map_err(|_| STORAGE)?;
        runtime.snapshot = next;
        Ok(())
    }

    fn enqueue(&self, runtime: &mut Runtime, job: Job) -> Result<(), String> {
        let old = &runtime.snapshot;
        if old.removed.contains(&job.job_id) {
            return Ok(());
        }
        if let Some(existing) = old
            .jobs
            .iter()
            .find(|existing| existing.job_id == job.job_id)
        {
            return if existing.same_request(&job) {
                Ok(())
            } else {
                Err(INVALID.into())
            };
        }
        if old.jobs.iter().any(|existing| {
            existing.state == State::Pending && existing.resource() == job.resource()
        }) {
            return Err(DUPLICATE.into());
        }
        if old.jobs.len() >= MAX_JOBS {
            return Err(CAPACITY.into());
        }
        let mut next = old.clone();
        next.jobs.push(job);
        self.save(runtime, next)
    }

    fn remove(&self, runtime: &mut Runtime, id: &str) -> Result<(), String> {
        if runtime
            .workers
            .get(id)
            .is_some_and(|worker| worker.in_flight)
        {
            return Err(IN_FLIGHT.into());
        }
        let Some(index) = runtime
            .snapshot
            .jobs
            .iter()
            .position(|job| job.job_id == id)
        else {
            return Ok(());
        };
        let mut next = runtime.snapshot.clone();
        next.jobs.remove(index);
        if next.removed.len() == MAX_REMOVED {
            next.removed.remove(0);
        }
        next.removed.push(id.into());
        self.save(runtime, next)?;
        self.wake.notify_all();
        Ok(())
    }

    // One task per pending job, bounded by the queue limit. Each target can back off independently.
    fn start_workers(self: &Arc<Self>, runtime: &mut Runtime) {
        for job in &runtime.snapshot.jobs {
            if job.state != State::Pending || runtime.workers.contains_key(&job.job_id) {
                continue;
            }
            let queue = Arc::clone(self);
            let id = job.job_id.clone();
            runtime.workers.insert(id.clone(), Worker::default());
            if thread::Builder::new()
                .name("naru-bookmark-outbox".into())
                .spawn(move || queue.run(&id))
                .is_err()
            {
                runtime.workers.remove(&job.job_id);
            }
        }
    }

    fn run(self: Arc<Self>, id: &str) {
        let mut next_attempt = Instant::now();
        let mut delay = FIRST_DELAY;
        let mut terminal = None;
        // A panic while updating the runtime may interrupt a durable commit.
        // Leave the snapshot on disk for the next open to reconcile.
        let Ok(mut runtime) = self.runtime.lock() else {
            return;
        };
        loop {
            let Some(index) = runtime
                .snapshot
                .jobs
                .iter()
                .position(|job| job.job_id == id)
            else {
                runtime.workers.remove(id);
                break;
            };
            let worker = runtime.workers.get_mut(id).expect("outbox worker");
            if worker.retry_now {
                worker.retry_now = false;
                next_attempt = Instant::now();
                delay = FIRST_DELAY;
            }
            let wait = next_attempt.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                let Ok((locked, _)) = self.wake.wait_timeout(runtime, wait) else {
                    return;
                };
                runtime = locked;
                continue;
            }

            if terminal.is_none() {
                worker.in_flight = true;
                let job = runtime.snapshot.jobs[index].clone();
                drop(runtime);
                if let Attempt::Complete(state) = delivery::send(&job) {
                    terminal = Some(state);
                }
                let Ok(locked) = self.runtime.lock() else {
                    return;
                };
                runtime = locked;
                runtime
                    .workers
                    .get_mut(id)
                    .expect("outbox worker")
                    .in_flight = false;
            }
            if let Some(state) = terminal {
                let mut next = runtime.snapshot.clone();
                let job = next
                    .jobs
                    .iter_mut()
                    .find(|job| job.job_id == id)
                    .expect("in-flight job");
                job.state = state;
                job.token = None;
                job.value = None;
                if self.save(&mut runtime, next).is_ok() {
                    runtime.workers.remove(id);
                    break;
                }
            }
            // A known result only retries the storage commit. After a crash, the
            // pending record on disk allows delivery to reconcile by reading the server.
            next_attempt = Instant::now() + delay;
            delay = (delay * 2).min(MAX_DELAY);
        }
    }
}

fn load(path: &Path) -> Result<Snapshot, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Snapshot::default()),
        Err(_) => return Err(STORAGE.into()),
    };
    let mut sealed = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut sealed)
        .map_err(|_| STORAGE)?;
    if sealed.len() > MAX_FILE_BYTES {
        return Err(STORAGE.into());
    }
    let plain = credentials::protect(&sealed, false).map_err(|_| STORAGE)?;
    let snapshot: Snapshot = serde_json::from_slice(&plain).map_err(|_| STORAGE)?;
    if !snapshot.valid() {
        return Err(STORAGE.into());
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests;
