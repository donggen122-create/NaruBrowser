use serde_json::{json, Value};

use super::{Action, Job, Scope, State};
use crate::device_service;

pub(super) enum Attempt {
    Complete(State),
    Retry,
}

pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: Value,
}

pub(super) fn send(job: &Job) -> Attempt {
    let Some(token) = &job.token else {
        return Attempt::Complete(State::Failed);
    };
    attempt(job, |operation, body| {
        let input = request_payload(job, token, operation, body);
        let request = serde_json::to_vec(&input).ok()?;
        let reply = device_service::request(&request, "cloud-sync").ok()?;
        Some(Reply {
            status: u16::try_from(reply["status"].as_u64()?).ok()?,
            body: reply["body"].clone(),
        })
    })
}

pub(super) fn request_payload(
    job: &Job,
    token: &str,
    operation: &str,
    body: Option<Value>,
) -> Value {
    let (endpoint, account_id, object_id) = job.resource();
    let mut input = json!({
        "type": "naru_device_request",
        "endpoint": endpoint,
        "account_id": account_id,
        "token": token,
        "operation": operation,
    });
    if let Some(object_id) = object_id {
        input["object_id"] = json!(object_id);
    }
    if let Some(body) = body {
        input["body"] = body;
    }
    input
}

pub(super) fn attempt(
    job: &Job,
    mut request: impl FnMut(&str, Option<Value>) -> Option<Reply>,
) -> Attempt {
    let Some(next_version) = job.expected_version.checked_add(1) else {
        return Attempt::Complete(State::Failed);
    };
    let (get_operation, put_operation, delete_operation) = if job.scope == Scope::Shortcuts {
        ("shortcuts_get", "shortcuts_put", "shortcuts_delete")
    } else {
        ("object_get", "object_put", "object_delete")
    };
    let current = match get(job, request(get_operation, None)) {
        Ok(current) => current,
        Err(result) => return result,
    };
    if matches_delivery(job, next_version, current.as_ref()) {
        return Attempt::Complete(State::Sent);
    }
    if !can_write(job, current.as_ref()) {
        return Attempt::Complete(State::Conflict);
    }
    let (operation, body) = match job.action {
        Action::Upload => (
            put_operation,
            json!({"expected_version": job.expected_version, "value": job.value}),
        ),
        Action::Delete => (
            delete_operation,
            json!({"expected_version": job.expected_version}),
        ),
    };
    let Some(reply) = request(operation, Some(body)) else {
        return Attempt::Retry;
    };
    match reply.status {
        200 if matches_delivery(job, next_version, object(job, reply.body).as_ref()) => {
            Attempt::Complete(State::Sent)
        }
        200 | 409 => match get(job, request(get_operation, None)) {
            Ok(found) if matches_delivery(job, next_version, found.as_ref()) => {
                Attempt::Complete(State::Sent)
            }
            Ok(found) if reply.status == 409 || !can_write(job, found.as_ref()) => {
                Attempt::Complete(State::Conflict)
            }
            Ok(_) => Attempt::Retry,
            Err(result) => result,
        },
        status => failure(status),
    }
}

struct Object {
    version: u64,
    value: Option<Value>,
}

fn get(job: &Job, response: Option<Reply>) -> Result<Option<Object>, Attempt> {
    let reply = response.ok_or(Attempt::Retry)?;
    match reply.status {
        200 => object(job, reply.body)
            .map(Some)
            .ok_or(Attempt::Complete(State::Failed)),
        404 if job.scope != Scope::Shortcuts => Ok(None),
        status => Err(failure(status)),
    }
}

fn object(job: &Job, mut body: Value) -> Option<Object> {
    let version = body["version"].as_u64()?;
    let deleted = body["deleted"].as_bool()?;
    if body["id"] != job.target.object_id {
        return None;
    }
    if job.scope == Scope::Shortcuts {
        if !device_service::fields(&body, &["id", "version", "deleted", "value"]) {
            return None;
        }
        if version == 0 {
            return (!deleted && body["value"].is_null()).then_some(Object {
                version,
                value: None,
            });
        }
        if deleted != body["value"].is_null() {
            return None;
        }
    } else if version == 0 {
        return None;
    }
    let value = if deleted {
        if !body.get("value").is_none_or(Value::is_null) {
            return None;
        }
        None
    } else {
        Some(body.as_object_mut()?.remove("value")?)
    };
    Some(Object { version, value })
}

fn matches_delivery(job: &Job, next_version: u64, current: Option<&Object>) -> bool {
    // An exact tombstone version confirms the requested end state; tombstones carry no type.
    current.is_some_and(|current| current.version == next_version && current.value == job.value)
}

fn can_write(job: &Job, current: Option<&Object>) -> bool {
    if current.map_or(0, |object| object.version) != job.expected_version {
        return false;
    }
    match (job.action, current.and_then(|object| object.value.as_ref())) {
        (Action::Upload, None) => true,
        (Action::Upload, Some(value)) => {
            job.scope.valid_remote_value(value)
                && job
                    .value
                    .as_ref()
                    .is_some_and(|snapshot| snapshot["kind"] == value["kind"])
        }
        (Action::Delete, Some(value)) => job.scope.valid_remote_value(value),
        (Action::Delete, None) => false,
    }
}

fn failure(status: u16) -> Attempt {
    match status {
        401 | 403 => Attempt::Complete(State::Unauthorized),
        408 | 429 | 500..=599 => Attempt::Retry,
        _ => Attempt::Complete(State::Failed),
    }
}
