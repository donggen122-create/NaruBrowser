use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    Method, Request, Response, StatusCode, Uri,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::{
    state::{
        checked_memory_id, valid_id, valid_transfer_id, Failure, NewShare, NewtabShortcutsValue,
        RecoveryAccess, SecretHash, ShareMessage, State,
    },
    store::Store,
};

mod channels;
mod vault_sync;

const MAX_BODY_BYTES: usize = 64 * 1024;

pub struct App {
    writer: Arc<Mutex<Store>>,
    published: RwLock<State>,
    hosts: Vec<String>,
    pub proxy_config: Arc<crate::tls::TrustedMtlsProxyConfig>,
    #[cfg(test)]
    pub telemetry: Arc<BenchTelemetry>,
}

#[cfg(test)]
#[derive(Default)]
pub struct BenchTelemetry {
    pub lock_waits_us: std::sync::Mutex<Vec<u64>>,
    pub commit_syncs_us: std::sync::Mutex<Vec<u64>>,
    pub read_latencies_us: std::sync::Mutex<Vec<u64>>,
}

impl App {
    pub fn new(store: Store, bind: SocketAddr, host: Option<String>) -> Self {
        let hosts = match host {
            Some(host) => vec![host],
            None => vec![bind.to_string(), format!("localhost:{}", bind.port())],
        };
        store
            .state()
            .populate_revocation_registry(crate::tls::global_revocation_registry());
        Self {
            published: RwLock::new(store.state().snapshot()),
            writer: Arc::new(Mutex::new(store)),
            hosts,
            proxy_config: Arc::new(crate::tls::TrustedMtlsProxyConfig::from_env()),
            #[cfg(test)]
            telemetry: Arc::new(BenchTelemetry::default()),
        }
    }

    #[allow(dead_code)]
    pub fn with_proxy_config(mut self, config: crate::tls::TrustedMtlsProxyConfig) -> Self {
        self.proxy_config = Arc::new(config);
        self
    }
}

#[cfg(test)]
impl App {
    #[allow(dead_code)]
    pub fn writer(&self) -> Arc<Mutex<Store>> {
        self.writer.clone()
    }
    #[allow(dead_code)]
    pub fn published_state(&self) -> State {
        self.published.read().unwrap().snapshot()
    }
}

pub async fn respond(
    app: Arc<App>,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let reply = handle(app, request).await.unwrap_or_else(Reply::failure);
    Ok(reply.into_http())
}

pub fn handle_proxy_attestation(
    config: &crate::tls::TrustedMtlsProxyConfig,
    headers: &mut HeaderMap,
    peer_addr: Option<SocketAddr>,
    now_sec: u64,
) -> Option<crate::tls::VerifiedPeerCert> {
    let cert_spki_hdr = unique_header(headers, HeaderName::from_static("x-client-cert-spki"));
    let cert_serial_hdr = unique_header(headers, HeaderName::from_static("x-client-cert-serial")).unwrap_or("");
    let cert_not_after_hdr = unique_header(headers, HeaderName::from_static("x-client-cert-not-after"));
    let proxy_sig_hdr = unique_header(headers, HeaderName::from_static("x-naru-proxy-sig"));

    let is_trusted_proxy = peer_addr
        .map(|addr| config.is_trusted_proxy_ip(&addr.ip()))
        .unwrap_or(false);

    let mut verified = None;
    if is_trusted_proxy {
        if let (Some(secret), Some(spki_hex), Some(not_after_str), Some(sig_hex)) = (
            config.proxy_secret.as_deref(),
            cert_spki_hdr,
            cert_not_after_hdr,
            proxy_sig_hdr,
        ) {
            if let Ok(not_after) = not_after_str.parse::<u64>() {
                if not_after > now_sec
                    && crate::tls::verify_proxy_attestation(
                        secret,
                        spki_hex,
                        cert_serial_hdr,
                        not_after,
                        sig_hex,
                    )
                {
                    if let Some(spki_bytes) = crate::tls::parse_spki_sha256_hex(spki_hex) {
                        verified = Some(crate::tls::VerifiedPeerCert::new(
                            spki_bytes,
                            cert_serial_hdr.to_string(),
                            not_after,
                        ));
                    }
                }
            }
        }
    }

    // Strip external client-cert headers so untrusted raw headers are never trusted downstream
    headers.remove("x-client-cert-spki");
    headers.remove("x-client-cert-serial");
    headers.remove("x-client-cert-not-after");
    headers.remove("x-naru-proxy-sig");

    verified
}

async fn handle(app: Arc<App>, request: Request<Incoming>) -> Result<Reply, Failure> {
    let peer_addr = request.extensions().get::<SocketAddr>().copied();
    let (mut parts, body) = request.into_parts();
    check_boundary(&app.hosts, &parts.method, &parts.uri, &parts.headers)?;

    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::new(503, "clock_unavailable"))?
        .as_secs();

    if let Some(peer_cert) = handle_proxy_attestation(&app.proxy_config, &mut parts.headers, peer_addr, now_sec) {
        parts.extensions.insert(peer_cert);
    }

    let peer_cert = parts.extensions.get::<crate::tls::VerifiedPeerCert>().cloned();

    vault_sync::preflight_put_request(
        &app.published,
        &parts.method,
        &parts.uri,
        &parts.headers,
        peer_cert.as_ref(),
        now_sec,
    )?;

    let body_limit = vault_sync::body_limit_for(&parts.method, parts.uri.path());
    let bytes = Limited::new(body, body_limit)
        .collect()
        .await
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                Failure::new(413, "body_too_large")
            } else {
                Failure::new(400, "invalid_body")
            }
        })?
        .to_bytes();
    if parts.method == Method::GET {
        if let Some((content, content_type)) = asset(parts.uri.path()) {
            require_empty(&bytes)?;
            if parts.uri.query().is_some() {
                return Err(Failure::new(400, "invalid_query"));
            }
            return Ok(Reply::asset(content, content_type));
        }
    }
    if !bytes.is_empty() && !json_content_type(&parts.headers) {
        return Err(Failure::new(415, "json_required"));
    }
    // Acquire before entering the blocking pool. The guard stays with a commit even if the
    // client disconnects, and timed-out waiting connections do not leave work queued.
    #[cfg(test)]
    let lock_start = std::time::Instant::now();
    let mut writer = if parts.method == Method::GET {
        None
    } else {
        Some(app.writer.clone().lock_owned().await)
    };
    #[cfg(test)]
    let lock_wait_us = lock_start.elapsed().as_micros() as u64;
    #[cfg(test)]
    let telemetry = app.telemetry.clone();
    tokio::task::spawn_blocking(move || {
        let now = now_sec;
        if let Some(store) = writer.as_mut() {
            #[cfg(test)]
            let commit_start = std::time::Instant::now();
            let reply = dispatch_with_peer_cert(
                store,
                &parts.method,
                &parts.uri,
                &parts.headers,
                peer_cert.as_ref(),
                &bytes,
                now,
            )?;
            *app.published
                .write()
                .map_err(|_| Failure::new(503, "worker_unavailable"))? = store.state().snapshot();
            #[cfg(test)]
            let commit_sync_us = commit_start.elapsed().as_micros() as u64;
            #[cfg(test)]
            {
                telemetry.lock_waits_us.lock().unwrap().push(lock_wait_us);
                telemetry.commit_syncs_us.lock().unwrap().push(commit_sync_us);
            }
            Ok(reply)
        } else {
            #[cfg(test)]
            let read_start = std::time::Instant::now();
            let snapshot = app
                .published
                .read()
                .map_err(|_| Failure::new(503, "worker_unavailable"))?
                .snapshot();
            let res = read_request_with_peer_cert(
                &snapshot,
                &parts.uri,
                &parts.headers,
                peer_cert.as_ref(),
                &bytes,
                now,
            );
            #[cfg(test)]
            {
                let read_us = read_start.elapsed().as_micros() as u64;
                telemetry.read_latencies_us.lock().unwrap().push(read_us);
            }
            res
        }
    })
    .await
    .map_err(|_| Failure::new(503, "worker_unavailable"))?
}

fn check_boundary(
    hosts: &[String],
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<(), Failure> {
    // Browser access is limited to two exact GET shapes: navigation and subresource loads of the
    // reader's static files, and the reader's own same-origin fetch of the public share read.
    // Neither is ever sent with `Origin`, and no CORS grant exists for cross-site reads.
    let fetch_site = headers.contains_key("sec-fetch-site");
    let same_origin_read = unique_header(headers, HeaderName::from_static("sec-fetch-site"))
        == Some("same-origin")
        && unique_header(headers, HeaderName::from_static("sec-fetch-dest"))
            .is_none_or(|dest| dest == "empty");
    let fetch_ok = match (method == Method::GET).then(|| route(uri.path())) {
        Some(Route::Asset) => true,
        Some(Route::PublicRead) => !fetch_site || same_origin_read,
        _ => !fetch_site,
    };
    if method == Method::OPTIONS
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
        || headers.contains_key(header::ACCESS_CONTROL_REQUEST_HEADERS)
        || !fetch_ok
    {
        return Err(Failure::new(403, "browser_request_forbidden"));
    }
    let host = unique_header(headers, header::HOST).ok_or_else(invalid_host)?;
    if uri.authority().is_some()
        || uri.scheme().is_some()
        || !hosts
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(invalid_host());
    }
    Ok(())
}

enum Route {
    Asset,
    PublicRead,
    Api,
}

fn route(path: &str) -> Route {
    if asset(path).is_some() {
        Route::Asset
    } else if matches!(
        path.split('/').collect::<Vec<_>>().as_slice(),
        ["", "v1", "public", "shares", _, _, _]
    ) {
        Route::PublicRead
    } else {
        Route::Api
    }
}

/// The recipient reader: exact paths, fixed content, no external assets.
fn asset(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "/share" => Some((include_str!("web/share.html"), "text/html; charset=utf-8")),
        "/share/reader.css" => Some((include_str!("web/reader.css"), "text/css; charset=utf-8")),
        "/share/reader.js" => Some((
            include_str!("web/reader.js"),
            "text/javascript; charset=utf-8",
        )),
        _ => None,
    }
}

const READER_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; img-src 'none'; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'none'";

fn invalid_host() -> Failure {
    Failure::new(400, "invalid_host")
}

fn unique_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn json_content_type(headers: &HeaderMap) -> bool {
    unique_header(headers, header::CONTENT_TYPE).is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
    })
}

#[allow(dead_code)]
fn read_request(
    state: &State,
    uri: &Uri,
    headers: &HeaderMap,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    read_request_with_peer_cert(state, uri, headers, None, bytes, now)
}

fn read_request_with_peer_cert(
    state: &State,
    uri: &Uri,
    headers: &HeaderMap,
    peer_cert: Option<&crate::tls::VerifiedPeerCert>,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    let path = uri.path().split('/').collect::<Vec<_>>();
    let query = uri.query();
    if query.is_some() && !matches!(path.as_slice(), ["", "v1", "accounts", _, "changes"]) {
        return Err(Failure::new(400, "invalid_query"));
    }
    match path.as_slice() {
        ["", "healthz"] => {
            require_empty(bytes)?;
            Reply::json(200, json!({"status":"ok","api_version":1}))
        }
        ["", "v1", "public", "shares", account, id, generation] => {
            require_empty(bytes)?;
            read_share(state, (account, id, generation), headers, now)
        }
        ["", "v1", "accounts", account, rest @ ..] => {
            let account = checked_id(account)?;
            let actor = authenticate(state, account, headers, peer_cert, now)?;
            let record = &state.accounts[account];
            match rest {
                ["recovery-key"] => {
                    actor.require_admin()?;
                    require_empty(bytes)?;
                    Reply::json(200, record.recovery_status(account))
                }
                ["devices"] => {
                    actor.require_admin()?;
                    require_empty(bytes)?;
                    let devices = record.devices().collect::<Vec<_>>();
                    Reply::json(200, json!({"devices": devices}))
                }
                ["objects", id] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let object = record.object(checked_id(id)?)?;
                    Reply::json(200, object)
                }
                ["newtab-shortcuts"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    Reply::json(200, record.newtab_shortcuts())
                }
                ["memory-copies"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    Reply::json(200, record.memory_copies(None))
                }
                ["memory-copies", "after", id] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let after = checked_memory_id(id)?;
                    Reply::json(200, record.memory_copies(Some(after)))
                }
                ["memory-copies", id] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let id = checked_memory_id(id)?;
                    Reply::json(200, record.memory_copy(id))
                }
                ["bookmark-copies"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    Reply::json(200, record.bookmark_copies(None))
                }
                ["bookmark-copies", "after", id] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let after = checked_id(id)?;
                    Reply::json(200, record.bookmark_copies(Some(after)))
                }
                ["tab-group-copies"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    Reply::json(200, record.tab_group_copies(None))
                }
                ["tab-group-copies", "after", id] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    if !valid_transfer_id(id) {
                        return Err(Failure::new(400, "invalid_id"));
                    }
                    let after = *id;
                    Reply::json(200, record.tab_group_copies(Some(after)))
                }
                ["changes"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let (after, limit) = parse_changes_query(query)?;
                    Reply::json(200, record.changes(after, limit)?)
                }
                ["merkle"] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    let node = crate::state::merkle::compute_merkle_node(record, "")?;
                    Reply::json(200, node)
                }
                ["merkle", prefix] => {
                    actor.require_device()?;
                    require_empty(bytes)?;
                    if prefix.len() == crate::state::merkle::MERKLE_DEPTH {
                        let leaves = crate::state::merkle::list_merkle_leaves(record, prefix)?;
                        Reply::json(200, leaves)
                    } else {
                        let node = crate::state::merkle::compute_merkle_node(record, prefix)?;
                        Reply::json(200, node)
                    }
                }
                ["commands", id] => {
                    require_empty(bytes)?;
                    let command = record.command(checked_id(id)?, actor.device_scope(), now)?;
                    Reply::json(200, command)
                }
                ["shares"] => {
                    require_empty(bytes)?;
                    let shares = record.shares(actor.device_scope(), now);
                    Reply::json(200, json!({"shares": shares}))
                }
                _ => channels::handle_account_get(record, actor, rest, bytes, now)
                    .unwrap_or_else(|| Err(Failure::not_found())),
            }
        }
        ["", "v1", "vault-sync", "envelopes", object_id] => vault_sync::handle_get(
            state,
            uri.path(),
            object_id,
            headers,
            peer_cert,
            bytes,
            now,
        ),
        _ => Err(Failure::not_found()),
    }
}

#[allow(dead_code)]
fn dispatch(
    store: &mut Store,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    dispatch_with_peer_cert(store, method, uri, headers, None, bytes, now)
}

fn dispatch_with_peer_cert(
    store: &mut Store,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer_cert: Option<&crate::tls::VerifiedPeerCert>,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    if *method == Method::GET {
        return read_request_with_peer_cert(store.state(), uri, headers, peer_cert, bytes, now);
    }
    let path = uri.path().split('/').collect::<Vec<_>>();
    let query = uri.query();
    if query.is_some() && !matches!(path.as_slice(), ["", "v1", "accounts", _, "changes"]) {
        return Err(Failure::new(400, "invalid_query"));
    }
    match (method.as_str(), path.as_slice()) {
        ("POST", ["", "v1", "accounts"]) => create_account(store, headers, bytes),
        ("POST", ["", "v1", "accounts", account, "recover"]) => {
            recover_account(store, checked_id(account)?, headers, bytes)
        }
        ("POST", ["", "v1", "accounts", account, "hooks", hook_id]) => {
            channels::trigger_webhook(store, account, hook_id, headers, bytes, now)
        }
        ("POST", ["", "v1", "hooks", hook_id]) => {
            channels::trigger_webhook_by_hook_id(store, hook_id, headers, bytes, now)
        }
        ("POST", ["", "v1", "accounts", account, "channels", channel_id, "webhook"]) => {
            channels::ingest_channel_webhook(store, account, channel_id, headers, bytes, now)
        }
        (_, ["", "v1", "accounts", account, rest @ ..]) => {
            let account = checked_id(account)?;
            let actor = authenticate(store.state(), account, headers, peer_cert, now)?;
            account_request(store, account, actor, method, rest, bytes, now)
        }
        ("PUT", ["", "v1", "vault-sync", "envelopes", object_id]) => vault_sync::handle_put(
            store,
            uri.path(),
            object_id,
            headers,
            peer_cert,
            bytes,
            now,
        ),
        ("DELETE", ["", "v1", "vault-sync", "envelopes", object_id]) => vault_sync::handle_delete(
            store,
            uri.path(),
            object_id,
            headers,
            peer_cert,
            bytes,
            now,
        ),
        _ => Err(Failure::not_found()),
    }
}

fn create_account(store: &mut Store, headers: &HeaderMap, bytes: &[u8]) -> Result<Reply, Failure> {
    let bootstrap = bearer(headers)
        .and_then(SecretHash::parse)
        .ok_or_else(Failure::unauthorized)?;
    if !store.state().bootstrap_matches(bootstrap) {
        return Err(Failure::unauthorized());
    }
    let request: CreateAccount = parse_json(bytes)?;
    let id = checked_id(&request.account_id)?;
    let secret = parse_credential(&request.admin_secret)?;
    store.update(|state| {
        let created = state.create_account(id, secret)?;
        Reply::changed(if created { 201 } else { 200 }, json!({"id": id}), created)
    })
}

fn recover_account(
    store: &mut Store,
    id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<Reply, Failure> {
    let unauthorized = Failure::unauthorized;
    let hash = bearer(headers)
        .and_then(SecretHash::parse)
        .ok_or_else(unauthorized)?;
    let account = store.state().accounts.get(id).ok_or_else(unauthorized)?;
    let access = account.recovery_access(hash).ok_or_else(unauthorized)?;
    let admin = parse_json::<RecoverAccount>(bytes)
        .and_then(|request| parse_credential(&request.admin_secret));
    if matches!(access, RecoveryAccess::Receipt) {
        if !admin.is_ok_and(|hash| account.is_admin(hash)) {
            return Err(unauthorized());
        }
        return Reply::json(200, account.recovery_status(id));
    }
    let admin = admin?;
    store.update(|state| {
        state.recover_account(id, hash, admin)?;
        Reply::changed(200, state.accounts[id].recovery_status(id), true)
    })
}

#[allow(clippy::too_many_arguments)]
fn account_request(
    store: &mut Store,
    account: &str,
    actor: Actor<'_>,
    method: &Method,
    path: &[&str],
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    match (method.as_str(), path) {
        ("PUT", ["recovery-key"]) => {
            actor.require_admin()?;
            let request: SetRecoveryKey = parse_json(bytes)?;
            let hash = parse_credential(&request.recovery_secret)?;
            store.update(|state| {
                let changed = state.set_recovery_key(account, request.expected_version, hash)?;
                Reply::changed(
                    200,
                    state.accounts[account].recovery_status(account),
                    changed,
                )
            })
        }
        ("PUT", ["devices", id]) => {
            actor.require_admin()?;
            let id = checked_id(id)?;
            let request: RegisterDevice = parse_json(bytes)?;
            let spki = match request.cert_spki_sha256.as_deref() {
                Some(hex) => Some(
                    crate::tls::parse_spki_sha256_hex(hex)
                        .ok_or_else(|| Failure::new(400, "invalid_cert_spki"))?,
                ),
                None => None,
            };
            let secret = parse_credential(&request.device_secret)?;
            let existing = store.state().accounts[account].device_retry(
                id,
                secret,
                &request.label,
                spki,
            )?;
            if existing {
                return Reply::json(200, json!({"id": id}));
            }
            if store.state().credential_is_used(secret) {
                return Err(Failure::new(400, "credential_reused"));
            }
            store.update(|state| {
                account_mut(state, account).register_device(id, secret, request.label, spki)?;
                Reply::changed(201, json!({"id": id}), true)
            })
        }
        ("DELETE", ["devices", id]) => {
            actor.require_admin()?;
            require_empty(bytes)?;
            let id = checked_id(id)?;
            let spki = store
                .state()
                .accounts
                .get(account)
                .and_then(|a| a.device_spki(id));
            let mut changed = false;
            let reply = store.update(|state| {
                changed = account_mut(state, account).revoke_device(id, now)?;
                Reply::changed(200, json!({"id": id, "revoked": true}), changed)
            })?;
            if changed {
                crate::tls::global_revocation_registry().revoke_device(account, id, spki);
            }
            Ok(reply)
        }
        ("PUT", ["newtab-shortcuts"]) => {
            actor.require_device()?;
            let request: WriteObject<NewtabShortcutsValue> = parse_json(bytes)?;
            write_newtab_shortcuts(
                store,
                account,
                request.expected_version,
                Some(request.value),
            )
        }
        ("DELETE", ["newtab-shortcuts"]) => {
            actor.require_device()?;
            let request: DeleteObject = parse_json(bytes)?;
            write_newtab_shortcuts(store, account, request.expected_version, None)
        }
        ("PUT", ["memory-copies", id]) => {
            actor.require_device()?;
            let id = checked_memory_id(id)?;
            let request: WriteMemoryCopy = parse_json(bytes)?;
            store.update(|state| {
                let (copy, changed) = account_mut(state, account).write_memory_copy(
                    id,
                    request.expected_version,
                    Some(&request.text),
                )?;
                Reply::changed(200, copy, changed)
            })
        }
        ("DELETE", ["memory-copies", id]) => {
            actor.require_device()?;
            let id = checked_memory_id(id)?;
            let request: DeleteObject = parse_json(bytes)?;
            store.update(|state| {
                let (copy, changed) = account_mut(state, account).write_memory_copy(
                    id,
                    request.expected_version,
                    None,
                )?;
                Reply::changed(200, copy, changed)
            })
        }
        ("PUT", ["objects", id]) => {
            actor.require_device()?;
            let request: WriteObject<Value> = parse_json(bytes)?;
            write_object(
                store,
                account,
                id,
                request.expected_version,
                Some(request.value),
            )
        }
        ("DELETE", ["objects", id]) => {
            actor.require_device()?;
            let request: DeleteObject = parse_json(bytes)?;
            write_object(store, account, id, request.expected_version, None)
        }
        ("PUT", ["commands", id]) => {
            actor.require_admin()?;
            let id = checked_id(id)?;
            let request: Enqueue = parse_json(bytes)?;
            checked_id(&request.target)?;
            store.update(|state| {
                let (command, changed) = account_mut(state, account).enqueue(
                    id,
                    request.target,
                    request.payload,
                    now,
                )?;
                Reply::changed(if changed { 201 } else { 200 }, command, changed)
            })
        }
        ("POST", ["commands", "claim"]) => {
            let device = actor.require_device()?;
            let request: Claim = parse_json(bytes)?;
            let claim_id = checked_id(&request.claim_id)?;
            store.update(|state| {
                let (command, changed) =
                    account_mut(state, account).claim(device, claim_id, now)?;
                match command {
                    Some(command) => Reply::changed(200, command, changed),
                    None => Ok((Reply::empty(204), false)),
                }
            })
        }
        ("POST", ["commands", id, "result"]) => {
            let device = actor.require_device()?;
            let id = checked_id(id)?;
            let request: Complete = parse_json(bytes)?;
            let claim_id = checked_id(&request.claim_id)?;
            store.update(|state| {
                let (command, changed) = account_mut(state, account).complete(
                    id,
                    device,
                    claim_id,
                    request.result,
                    now,
                )?;
                Reply::changed(200, command, changed)
            })
        }
        ("POST", ["commands", id, "cancel"]) => {
            actor.require_admin()?;
            require_empty(bytes)?;
            let id = checked_id(id)?;
            store.update(|state| {
                let (command, changed) = account_mut(state, account).cancel(id, now)?;
                Reply::changed(200, command, changed)
            })
        }
        ("POST", ["shares"]) => {
            let request: CreateShare = parse_json(bytes)?;
            let id = checked_id(&request.id)?.to_owned();
            let secret = SecretHash::parse_share(&request.share_secret)
                .ok_or_else(|| Failure::new(400, "invalid_secret"))?;
            let new = NewShare {
                id,
                secret,
                ttl_seconds: request.ttl_seconds,
                title: request.title,
                messages: request.messages,
            };
            store.update(|state| {
                let (share, changed) =
                    account_mut(state, account).create_share(new, actor.device_scope(), now)?;
                Reply::changed(if changed { 201 } else { 200 }, share, changed)
            })
        }
        ("DELETE", ["shares", id]) => {
            require_empty(bytes)?;
            let id = checked_id(id)?;
            store.update(|state| {
                let (share, changed) =
                    account_mut(state, account).revoke_share(id, actor.device_scope(), now)?;
                Reply::changed(200, share, changed)
            })
        }
        _ => channels::handle_account_mutate(store, account, actor, method, path, bytes, now)
            .unwrap_or_else(|| Err(Failure::not_found())),
    }
}

/// Every failure (bad account/id/token, missing, expired, revoked) is the same `404`.
fn read_share(
    state: &State,
    (account, id, generation): (&str, &str, &str),
    headers: &HeaderMap,
    now: u64,
) -> Result<Reply, Failure> {
    let secret = bearer(headers).and_then(SecretHash::parse_share);
    // Canonical decimal only, so `01` cannot alias `1`.
    let generation = generation
        .parse::<u64>()
        .ok()
        .filter(|value| value.to_string() == generation);
    let share = secret.zip(generation).and_then(|(secret, generation)| {
        state
            .accounts
            .get(account)
            .and_then(|account| account.read_share(id, generation, secret, now))
    });
    Reply::json(200, share.ok_or_else(Failure::not_found)?)
}

fn write_object(
    store: &mut Store,
    account: &str,
    id: &str,
    expected: u64,
    value: Option<Value>,
) -> Result<Reply, Failure> {
    let id = checked_id(id)?;
    store.update(|state| {
        let (object, changed) = account_mut(state, account).write_object(id, expected, value)?;
        Reply::changed(200, object, changed)
    })
}

fn write_newtab_shortcuts(
    store: &mut Store,
    account: &str,
    expected: u64,
    value: Option<NewtabShortcutsValue>,
) -> Result<Reply, Failure> {
    store.update(|state| {
        let (shortcuts, changed) =
            account_mut(state, account).write_newtab_shortcuts(expected, value)?;
        Reply::changed(200, shortcuts, changed)
    })
}

fn account_mut<'a>(state: &'a mut State, id: &str) -> &'a mut crate::state::Account {
    state.accounts.get_mut(id).expect("authenticated account")
}

enum Actor<'a> {
    Admin,
    Device(&'a str),
}

impl<'a> Actor<'a> {
    fn device_scope(&self) -> Option<&'a str> {
        match self {
            Self::Admin => None,
            Self::Device(id) => Some(id),
        }
    }

    fn require_admin(&self) -> Result<(), Failure> {
        if matches!(self, Self::Admin) {
            Ok(())
        } else {
            Err(Failure::new(403, "admin_required"))
        }
    }

    fn require_device(&self) -> Result<&'a str, Failure> {
        self.device_scope()
            .ok_or_else(|| Failure::new(403, "device_required"))
    }
}

pub(super) fn verify_peer_cert_for_device(
    acc_record: &crate::state::Account,
    id: &str,
    peer_cert: Option<&crate::tls::VerifiedPeerCert>,
    now: u64,
) -> Result<(), Failure> {
    let unauthorized = Failure::unauthorized;
    let device_spki = acc_record.device_spki(id);
    if let Some(expected_spki) = device_spki {
        let peer = peer_cert.ok_or_else(unauthorized)?;
        if !peer.is_valid_at(now) {
            return Err(unauthorized());
        }
        if !peer.matches_device_spki(&expected_spki) {
            return Err(unauthorized());
        }
        if crate::tls::global_revocation_registry().is_spki_revoked(&expected_spki) {
            return Err(unauthorized());
        }
    } else if let Some(peer) = peer_cert {
        if !peer.is_valid_at(now) {
            return Err(unauthorized());
        }
        if crate::tls::global_revocation_registry().is_spki_revoked(&peer.spki_sha256) {
            return Err(unauthorized());
        }
    }
    Ok(())
}

fn authenticate<'a>(
    state: &State,
    account: &str,
    headers: &'a HeaderMap,
    peer_cert: Option<&crate::tls::VerifiedPeerCert>,
    now: u64,
) -> Result<Actor<'a>, Failure> {
    let unauthorized = Failure::unauthorized;
    let acc_record = state.accounts.get(account).ok_or_else(unauthorized)?;
    let token = bearer(headers).ok_or_else(unauthorized)?;
    if let Some((id, secret)) = token.split_once('.') {
        if valid_id(id) {
            if let Some(hash) = SecretHash::parse(secret) {
                if acc_record.is_device(id, hash) {
                    verify_peer_cert_for_device(acc_record, id, peer_cert, now)?;
                    return Ok(Actor::Device(id));
                }
            }
        }
    } else if SecretHash::parse(token).is_some_and(|hash| acc_record.is_admin(hash)) {
        return Ok(Actor::Admin);
    }
    Err(unauthorized())
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = unique_header(headers, header::AUTHORIZATION)?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then_some(token)
}

fn checked_id(id: &str) -> Result<&str, Failure> {
    valid_id(id)
        .then_some(id)
        .ok_or_else(|| Failure::new(400, "invalid_id"))
}

fn parse_credential(secret: &str) -> Result<SecretHash, Failure> {
    SecretHash::parse(secret).ok_or_else(|| Failure::new(400, "invalid_secret"))
}

fn require_empty(bytes: &[u8]) -> Result<(), Failure> {
    if bytes.is_empty() {
        Ok(())
    } else {
        Err(Failure::new(400, "unexpected_body"))
    }
}

fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(bytes).map_err(|_| Failure::new(400, "invalid_json"))
}

fn parse_changes_query(query: Option<&str>) -> Result<(u64, usize), Failure> {
    let invalid = || Failure::new(400, "invalid_query");
    let mut after = None;
    let mut limit = None;
    if let Some(query) = query {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').ok_or_else(invalid)?;
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(invalid());
            }
            match key {
                "after" if after.is_none() => after = Some(value.parse().map_err(|_| invalid())?),
                "limit" if limit.is_none() => limit = Some(value.parse().map_err(|_| invalid())?),
                _ => return Err(invalid()),
            }
        }
    }
    let limit = limit.unwrap_or(64);
    if !(1..=128).contains(&limit) {
        return Err(invalid());
    }
    Ok((after.unwrap_or(0), limit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAccount {
    account_id: String,
    admin_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetRecoveryKey {
    expected_version: u64,
    recovery_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoverAccount {
    admin_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterDevice {
    label: String,
    device_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cert_spki_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteObject<T> {
    expected_version: u64,
    value: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteMemoryCopy {
    expected_version: u64,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteObject {
    expected_version: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enqueue {
    target: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateShare {
    share_secret: String,
    id: String,
    ttl_seconds: u64,
    title: String,
    messages: Vec<ShareMessage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    claim_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    claim_id: String,
    result: Value,
}

#[derive(Debug)]
struct Reply {
    status: u16,
    body: Bytes,
    content_type: &'static str,
    document: bool,
}

impl Reply {
    fn json(status: u16, value: impl Serialize) -> Result<Self, Failure> {
        let body =
            serde_json::to_vec(&value).map_err(|_| Failure::new(503, "response_unavailable"))?;
        Ok(Self {
            status,
            body: body.into(),
            content_type: "application/json",
            document: false,
        })
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            body: Bytes::new(),
            content_type: "application/json",
            document: false,
        }
    }

    fn asset(content: &'static str, content_type: &'static str) -> Self {
        Self {
            status: 200,
            body: Bytes::from_static(content.as_bytes()),
            content_type,
            document: content_type.starts_with("text/html"),
        }
    }

    fn changed(status: u16, value: impl Serialize, changed: bool) -> Result<(Self, bool), Failure> {
        Ok((Self::json(status, value)?, changed))
    }

    fn failure(failure: Failure) -> Self {
        Self::json(failure.status, failure).unwrap_or_else(|_| Self::empty(500))
    }

    fn into_http(self) -> Response<Full<Bytes>> {
        let mut response = Response::new(Full::new(self.body));
        *response.status_mut() = StatusCode::from_u16(self.status).expect("fixed status");
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        headers.insert(
            HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow"),
        );
        if self.status != 204 {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(self.content_type),
            );
        }
        if self.document {
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(READER_CSP),
            );
            headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        }
        if self.status == 401 {
            headers.insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"naru-server\""),
            );
        }
        response
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod vault_sync_tests;
