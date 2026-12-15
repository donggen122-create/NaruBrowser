//! Keys are account IDs, account/field, or account/collection/id. IDs cannot contain '/'.
//! Each charge is the size of that member in the canonical legacy JSON representation.
use super::*;
use serde_json::json;
use std::io;

pub struct Change {
    pub key: String,
    pub value: Option<Vec<u8>>,
}
#[derive(Default)]
pub struct Changeset {
    pub rows: Vec<Change>,
    pub size_delta: i64,
}

fn encode<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(io::Error::other)
}
fn member_size(name: &str, value: Option<&[u8]>) -> i64 {
    // Quoted key, colon and comma. The first member's comma is adjusted for each map.
    value.map_or(0, |v| (name.len() + 4 + v.len()) as i64)
}
impl Changeset {
    fn member<T: Serialize>(
        &mut self,
        key: String,
        name: &str,
        old: Option<&T>,
        new: Option<&T>,
    ) -> io::Result<()> {
        let old = old.map(encode).transpose()?;
        let value = new.map(encode).transpose()?;
        if value != old {
            self.size_delta +=
                member_size(name, value.as_deref()) - member_size(name, old.as_deref());
            self.rows.push(Change { key, value });
        }
        Ok(())
    }
    fn optional<T: Serialize>(
        &mut self,
        id: &str,
        field: &str,
        old: Option<&Arc<T>>,
        new: Option<&Arc<T>>,
    ) -> io::Result<()> {
        if matches!((old,new),(Some(a),Some(b)) if Arc::ptr_eq(a,b)) {
            return Ok(());
        }
        self.member(format!("{id}/{field}"), field, old, new)
    }
    fn collection<T: Serialize>(
        &mut self,
        account: &str,
        field: &str,
        old: Option<&Records<T>>,
        new: &Records<T>,
        optional: bool,
    ) -> io::Result<()> {
        new.differences(old, |id, before, after| {
            self.member(format!("{account}/{field}/{id}"), id, before, after)
        })?;
        let occupied = i64::from(!new.is_empty()) - i64::from(old.is_some_and(|v| !v.is_empty()));
        // An optional map gains its field name, colon, braces and preceding comma.
        let wrapper_size = if optional {
            (field.len() + 6) as i64
        } else {
            0
        };
        self.size_delta += occupied * (wrapper_size - 1);
        Ok(())
    }
    fn vault_sync_collection(
        &mut self,
        account: &str,
        old: Option<&Records<vault_sync::VaultSyncRecord>>,
        new: &Records<vault_sync::VaultSyncRecord>,
    ) -> io::Result<()> {
        new.differences(old, |object_id, _before, after| {
            let value = after.map(encode).transpose()?;
            self.rows.push(Change {
                key: format!("vs:{account}/{object_id}"),
                value,
            });
            Ok(())
        })
    }
}

impl Account {
    fn header(&self) -> Value {
        let mut value = json!({"admin_hash":self.admin_hash,"cursor":self.cursor,"command_sequence":self.command_sequence,
            "devices":{},"objects":{},"commands":{},
            "webhooks":{},"webhook_events":{},"channels":{},"channel_inbound":{},"channel_replies":{}});
        if self.share_generation != 0 {
            value["share_generation"] = self.share_generation.into();
        }
        if self.webhook_event_sequence != 0 {
            value["webhook_event_sequence"] = self.webhook_event_sequence.into();
        }
        if !self.vault_sync_version_floors.is_empty() {
            value["vault_sync_version_floors"] = json!(self.vault_sync_version_floors);
        }
        value
    }
}
impl State {
    pub fn changes_since(&self, old: Option<&State>) -> io::Result<Changeset> {
        let mut out = Changeset::default();
        if old.is_none() {
            let value = encode(&State::new(self.bootstrap_hash))?;
            out.size_delta += value.len() as i64;
            out.rows.push(Change {
                key: String::new(),
                value: Some(value),
            });
        }
        out.size_delta += i64::from(old.is_some_and(|s| !s.accounts.is_empty()))
            - i64::from(!self.accounts.is_empty());
        self.accounts
            .differences(old.map(|s| &s.accounts), |id, before, after| {
                let account =
                    after.ok_or_else(|| io::Error::other("unexpected account removal"))?;
                out.member(
                    id.to_owned(),
                    id,
                    before.map(Account::header).as_ref(),
                    Some(&account.header()),
                )?;
                out.optional(
                    id,
                    "recovery",
                    before.and_then(|a| a.recovery.as_ref()),
                    account.recovery.as_ref(),
                )?;
                out.optional(
                    id,
                    "newtab_shortcuts",
                    before.and_then(|a| a.newtab_shortcuts.as_ref()),
                    account.newtab_shortcuts.as_ref(),
                )?;
                out.collection(
                    id,
                    "devices",
                    before.map(|a| &a.devices),
                    &account.devices,
                    false,
                )?;
                out.collection(
                    id,
                    "objects",
                    before.map(|a| &a.objects),
                    &account.objects,
                    false,
                )?;
                out.collection(
                    id,
                    "commands",
                    before.map(|a| &a.commands),
                    &account.commands,
                    false,
                )?;
                out.collection(
                    id,
                    "webhooks",
                    before.map(|a| &a.webhooks),
                    &account.webhooks,
                    false,
                )?;
                out.collection(
                    id,
                    "webhook_events",
                    before.map(|a| &a.webhook_events),
                    &account.webhook_events,
                    false,
                )?;
                out.collection(
                    id,
                    "channels",
                    before.map(|a| &a.channels),
                    &account.channels,
                    false,
                )?;
                out.collection(
                    id,
                    "channel_inbound",
                    before.map(|a| &a.channel_inbound),
                    &account.channel_inbound,
                    false,
                )?;
                out.collection(
                    id,
                    "channel_replies",
                    before.map(|a| &a.channel_replies),
                    &account.channel_replies,
                    false,
                )?;
                out.collection(
                    id,
                    "shares",
                    before.map(|a| &a.shares),
                    &account.shares,
                    true,
                )?;
                out.collection(
                    id,
                    "memory_copies",
                    before.map(|a| &a.memory_copies),
                    &account.memory_copies,
                    true,
                )?;
                out.vault_sync_collection(
                    id,
                    before.map(|a| &a.vault_sync_envelopes),
                    &account.vault_sync_envelopes,
                )?;
                Ok::<(), io::Error>(())
            })?;
        Ok(out)
    }
}

/// Rows arrive in binary key order, so each parent precedes its children.
pub fn restore_row(root: &mut Value, key: &str, bytes: &[u8]) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid server database row");
    let value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let fields: Vec<_> = key.split('/').collect();
    match fields.as_slice() {
        [""] if root.is_null() => {
            *root = value;
            if root
                .get("accounts")
                .and_then(Value::as_object)
                .is_none_or(|map| !map.is_empty())
            {
                return Err(invalid());
            }
        }
        [id] if valid_id(id) && root["accounts"].is_object() => {
            if !["devices", "objects", "commands"].iter().all(|k| {
                value
                    .get(k)
                    .and_then(Value::as_object)
                    .is_some_and(|v| v.is_empty())
            }) || ![
                "webhooks",
                "webhook_events",
                "channels",
                "channel_inbound",
                "channel_replies",
            ]
            .iter()
            .all(|k| {
                value
                    .get(k)
                    .is_none_or(|entry| entry.as_object().is_some_and(|v| v.is_empty()))
            }) || ["shares", "memory_copies", "recovery", "newtab_shortcuts"]
                .iter()
                .any(|k| value.get(k).is_some())
            {
                return Err(invalid());
            }
            root["accounts"][id] = value;
        }
        [id, field @ ("newtab_shortcuts" | "recovery")] if root["accounts"][id].is_object() => {
            root["accounts"][id][field] = value
        }
        [id, field @ ("devices"
        | "objects"
        | "commands"
        | "shares"
        | "memory_copies"
        | "webhooks"
        | "webhook_events"
        | "channels"
        | "channel_inbound"
        | "channel_replies"), row]
            if valid_id(row) && root["accounts"][id].is_object() =>
        {
            if !root["accounts"][id][field].is_object() {
                root["accounts"][id][field] = json!({});
            }
            root["accounts"][id][field][row] = value;
        }
        _ => return Err(invalid()),
    }
    Ok(())
}
