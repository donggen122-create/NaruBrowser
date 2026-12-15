//! HTTP API handlers and Pre-Auth 2 MiB DoS protection for Zero-Knowledge E2EE Vault Sync.
//!
//! Routes:
//! - `GET /v1/vault-sync/envelopes/{object_id}`
//! - `PUT /v1/vault-sync/envelopes/{object_id}`
//! - `DELETE /v1/vault-sync/envelopes/{object_id}`

use std::sync::RwLock;

use hyper::{header, HeaderMap, Method, Uri};

use super::{
    account_mut, bearer, json_content_type, parse_json, require_empty, unique_header,
    verify_peer_cert_for_device, Reply, MAX_BODY_BYTES,
};
use crate::{
    state::{
        valid_id,
        vault_sync::{
            valid_sync_object_id, DeleteVaultSyncRequest, PutVaultSyncRequest,
            MAX_VAULT_SYNC_BODY_BYTES,
        },
        Failure, SecretHash, State,
    },
    store::Store,
    tls::VerifiedPeerCert,
};

/// Parses a strict raw path `/v1/vault-sync/envelopes/{object_id}`, forbidding percent-encoding
/// and trailing slashes.
pub(super) fn parse_vault_sync_raw_path(raw_path: &str) -> Option<&str> {
    if raw_path.contains('%') || raw_path.ends_with('/') {
        return None;
    }
    let segs: Vec<&str> = raw_path.split('/').collect();
    if let ["", "v1", "vault-sync", "envelopes", object_id] = segs.as_slice() {
        if valid_sync_object_id(object_id) {
            return Some(object_id);
        }
    }
    None
}

/// Returns the per-route body limit. Only canonical `PUT /v1/vault-sync/envelopes/{object_id}`
/// receives the 2 MiB + 4096 B limit; all other routes strictly keep `MAX_BODY_BYTES` (64 KiB).
pub(super) fn body_limit_for(method: &Method, path: &str) -> usize {
    if *method == Method::PUT && parse_vault_sync_raw_path(path).is_some() {
        MAX_VAULT_SYNC_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    }
}

/// Identifies `(account_id, device_id)` across all accounts (`<= MAX_ACCOUNTS`) for `Actor::Device`
/// credentials while enforcing mTLS SPKI pinning, expiry, and revocation checks.
/// Admin tokens fail explicitly with `403 device_required`; invalid/revoked credentials return `401`.
pub(super) fn authenticate_device_across_accounts<'a>(
    state: &'a State,
    headers: &'a HeaderMap,
    peer_cert: Option<&VerifiedPeerCert>,
    now: u64,
) -> Result<(&'a str, &'a str), Failure> {
    let unauthorized = Failure::unauthorized;
    let token = bearer(headers).ok_or_else(unauthorized)?;

    if let Some((dev_id, secret)) = token.split_once('.') {
        if !valid_id(dev_id) {
            return Err(unauthorized());
        }
        let hash = SecretHash::parse(secret).ok_or_else(unauthorized)?;
        let mut matched = None;
        for (account_id, account) in state.accounts.iter() {
            if account.is_device(dev_id, hash) {
                matched = Some((account_id.as_str(), account));
            }
        }
        let (account_id, acc_record) = matched.ok_or_else(unauthorized)?;
        verify_peer_cert_for_device(acc_record, dev_id, peer_cert, now)?;
        return Ok((account_id, dev_id));
    }

    let hash = SecretHash::parse(token).ok_or_else(unauthorized)?;
    let mut is_any_admin = false;
    for account in state.accounts.values() {
        if account.is_admin(hash) {
            is_any_admin = true;
        }
    }
    if is_any_admin {
        Err(Failure::new(403, "device_required"))
    } else {
        Err(unauthorized())
    }
}

/// Pre-Auth header-stage guard executed BEFORE `Limited::new(body, ...).collect()` so unauthenticated,
/// admin, non-JSON, or declared-oversized `PUT /v1/vault-sync/envelopes/{object_id}` requests fail
/// immediately at 0 bytes of body buffered.
pub(super) fn preflight_put_request(
    published: &RwLock<State>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer_cert: Option<&VerifiedPeerCert>,
    now: u64,
) -> Result<(), Failure> {
    if *method != Method::PUT || parse_vault_sync_raw_path(uri.path()).is_none() {
        return Ok(());
    }
    if uri.query().is_some() {
        return Err(Failure::new(400, "invalid_query"));
    }
    {
        let state = published
            .read()
            .map_err(|_| Failure::new(503, "worker_unavailable"))?;
        let _ = authenticate_device_across_accounts(&state, headers, peer_cert, now)?;
    }
    if !json_content_type(headers) {
        return Err(Failure::new(415, "json_required"));
    }
    if headers.contains_key(header::CONTENT_LENGTH) {
        let len_str = unique_header(headers, header::CONTENT_LENGTH)
            .ok_or_else(|| Failure::new(400, "invalid_content_length"))?;
        let len: usize = len_str
            .trim()
            .parse()
            .map_err(|_| Failure::new(400, "invalid_content_length"))?;
        if len > MAX_VAULT_SYNC_BODY_BYTES {
            return Err(Failure::new(413, "body_too_large"));
        }
    }
    Ok(())
}

pub(super) fn handle_get(
    state: &State,
    raw_path: &str,
    object_id: &str,
    headers: &HeaderMap,
    peer_cert: Option<&VerifiedPeerCert>,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    let (account_id, _device_id) =
        authenticate_device_across_accounts(state, headers, peer_cert, now)?;
    require_empty(bytes)?;
    if parse_vault_sync_raw_path(raw_path) != Some(object_id) {
        return Err(Failure::new(400, "invalid_id"));
    }
    let record = state.accounts[account_id].vault_sync_envelope(object_id)?;
    Reply::json(200, record)
}

pub(super) fn handle_put(
    store: &mut Store,
    raw_path: &str,
    object_id: &str,
    headers: &HeaderMap,
    peer_cert: Option<&VerifiedPeerCert>,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    let (account_id, device_id) =
        authenticate_device_across_accounts(store.state(), headers, peer_cert, now)?;
    let account_id = account_id.to_owned();
    let device_id = device_id.to_owned();
    if parse_vault_sync_raw_path(raw_path) != Some(object_id) {
        return Err(Failure::new(400, "invalid_id"));
    }
    let req: PutVaultSyncRequest = parse_json(bytes)?;
    store.update(|state| {
        let (record, is_new, changed) = account_mut(state, &account_id).put_vault_sync_envelope(
            &account_id,
            object_id,
            &device_id,
            req,
            now,
        )?;
        Reply::changed(if is_new { 201 } else { 200 }, record, changed)
    })
}

pub(super) fn handle_delete(
    store: &mut Store,
    raw_path: &str,
    object_id: &str,
    headers: &HeaderMap,
    peer_cert: Option<&VerifiedPeerCert>,
    bytes: &[u8],
    now: u64,
) -> Result<Reply, Failure> {
    let (account_id, _device_id) =
        authenticate_device_across_accounts(store.state(), headers, peer_cert, now)?;
    let account_id = account_id.to_owned();
    if parse_vault_sync_raw_path(raw_path) != Some(object_id) {
        return Err(Failure::new(400, "invalid_id"));
    }
    let req: DeleteVaultSyncRequest = parse_json(bytes)?;
    store.update(|state| {
        let (view, changed) = account_mut(state, &account_id)
            .delete_vault_sync_envelope(object_id, req.expected_version)?;
        Reply::changed(200, view, changed)
    })
}
