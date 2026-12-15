use std::{collections::BTreeSet, ops::Bound};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) mod channels;
pub mod merkle;
mod memory_copies;
pub(crate) mod persistence;
mod records;
mod recovery;
pub(crate) mod vault_sync;
pub(crate) use memory_copies::checked_memory_id;
use records::Records;
pub(crate) use recovery::RecoveryAccess;
use recovery::RecoveryKey;
use std::sync::Arc;

const MAX_ACCOUNTS: usize = 16;
const MAX_DEVICES: usize = 64;
const MAX_OBJECTS: usize = 2048;
const MAX_COMMANDS: usize = 512;
const MAX_DEVICE_QUEUE: usize = 64;
const MAX_VALUE_BYTES: usize = 48 * 1024;
const MAX_COPY_PAGE: usize = 50;
const MAX_COPY_TITLE_CHARS: usize = 512;
const BOOKMARK_KIND: &str = "naru_bookmark_v1";
const FOLDER_KIND: &str = "naru_bookmark_folder_v1";
const NEWTAB_SHORTCUTS_ID: &str = "naru-newtab-shortcuts-v1";
const NEWTAB_SHORTCUTS_KIND: &str = "naru_newtab_shortcuts_v1";
const MAX_NEWTAB_SHORTCUTS: usize = 12;
const MAX_NEWTAB_TITLE_UNITS: usize = 80;
const MAX_NEWTAB_URL_UNITS: usize = 2048;
// Saved tab groups: object namespace and value shape shared with the browser's group-sync page.
const TAB_GROUP_PREFIX: &str = "naru-tabgroup-";
const TAB_GROUP_KIND: &str = "naru_saved_tab_group_v1";
const TAB_GROUP_COLORS: [&str; 9] = [
    "grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange",
];
const MAX_GROUP_NAME_UNITS: usize = 80;
const MAX_GROUP_TITLE_UNITS: usize = 200;
const MAX_GROUP_TABS: usize = 100;
const MAX_GROUP_URL_UNITS: usize = 8192;
const MAX_GROUP_WIRE_BYTES: usize = 40_000;
pub const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
pub const LEASE_SECONDS: u64 = 120;
const COMMAND_RETENTION_SECONDS: u64 = 7 * 24 * 60 * 60;
const MAX_SHARES: usize = 256;
const MAX_ACTIVE_SHARES: usize = 32;
const MAX_SHARE_MESSAGES: usize = 100;
const MAX_SHARE_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_SHARE_TEXT_BYTES: usize = 32 * 1024;
const MAX_SHARE_TITLE_BYTES: usize = 120;
pub const MIN_SHARE_TTL_SECONDS: u64 = 60;
pub const MAX_SHARE_TTL_SECONDS: u64 = 30 * 24 * 60 * 60;
const SHARE_RETENTION_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(transparent)]
pub struct SecretHash([u8; 32]);

impl SecretHash {
    /// Share link secrets are 32 random bytes as lowercase hex. The hash is domain separated so
    /// it can never equal a credential hash.
    pub fn parse_share(secret: &str) -> Option<Self> {
        if secret.len() != 64 {
            return None;
        }
        let mut bytes = [0u8; 32];
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        for (slot, pair) in bytes.iter_mut().zip(secret.as_bytes().chunks(2)) {
            *slot = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        let mut hasher = Sha256::new();
        hasher.update(b"naru-share-secret-v1\0");
        hasher.update(bytes);
        Some(Self(hasher.finalize().into()))
    }

    pub fn parse(secret: &str) -> Option<Self> {
        if secret.len() != 43 {
            return None;
        }
        let mut bytes = [0; 32];
        if URL_SAFE_NO_PAD.decode_slice(secret, &mut bytes).ok()? != bytes.len() {
            return None;
        }
        Some(Self(Sha256::digest(bytes).into()))
    }

    pub fn matches(self, secret: Self) -> bool {
        bool::from(self.0.ct_eq(&secret.0))
    }
}

#[derive(Debug, Serialize)]
pub struct Failure {
    #[serde(skip)]
    pub status: u16,
    pub error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_cursor: Option<u64>,
}

impl Failure {
    pub const fn new(status: u16, error: &'static str) -> Self {
        Self {
            status,
            error,
            current_version: None,
            current_cursor: None,
        }
    }

    pub const fn unauthorized() -> Self {
        Self::new(401, "unauthorized")
    }

    pub const fn not_found() -> Self {
        Self::new(404, "not_found")
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    schema_version: u8,
    bootstrap_hash: SecretHash,
    pub accounts: Records<Account>,
}

impl State {
    pub fn snapshot(&self) -> Self {
        Self {
            schema_version: self.schema_version,
            bootstrap_hash: self.bootstrap_hash,
            accounts: self.accounts.clone(),
        }
    }

    pub fn new(bootstrap_hash: SecretHash) -> Self {
        Self {
            schema_version: 1,
            bootstrap_hash,
            accounts: Records::new(),
        }
    }

    pub fn bootstrap_matches(&self, secret: SecretHash) -> bool {
        self.bootstrap_hash.matches(secret)
    }

    pub fn populate_revocation_registry(&self, registry: &crate::tls::PeerRevocationRegistry) {
        for (account_id, account) in self.accounts.iter() {
            for (device_id, spki) in account.revoked_devices_with_spki() {
                registry.revoke_device(account_id, device_id, spki);
            }
        }
    }

    pub fn create_account(&mut self, id: &str, admin: SecretHash) -> Result<bool, Failure> {
        if self.bootstrap_matches(admin) {
            return Err(Failure::new(400, "credential_reused"));
        }
        if let Some(existing) = self.accounts.get(id) {
            return if existing.admin_hash.matches(admin) {
                Ok(false)
            } else {
                Err(Failure::new(409, "account_exists"))
            };
        }
        if self
            .accounts
            .values()
            .any(|account| account.uses_secret(admin))
        {
            return Err(Failure::new(400, "credential_reused"));
        }
        if self.accounts.len() >= MAX_ACCOUNTS {
            return Err(Failure::new(507, "account_capacity"));
        }
        self.accounts.insert(id.to_owned(), Account::new(admin));
        Ok(true)
    }

    pub fn credential_is_used(&self, secret: SecretHash) -> bool {
        self.bootstrap_matches(secret)
            || self
                .accounts
                .values()
                .any(|account| account.uses_secret(secret))
    }

    pub fn valid(&self) -> bool {
        self.schema_version == 1
            && self.accounts.len() <= MAX_ACCOUNTS
            && self
                .accounts
                .iter()
                .all(|(id, account)| valid_id(id) && account.valid() && account.valid_vault_sync(id))
            && self.valid_recovery_credentials()
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    admin_hash: SecretHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<Arc<RecoveryKey>>,
    devices: Records<Device>,
    cursor: u64,
    objects: Records<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newtab_shortcuts: Option<Arc<NewtabShortcutsRecord>>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    memory_copies: Records<memory_copies::MemoryCopy>,
    command_sequence: u64,
    commands: Records<Command>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    shares: Records<Share>,
    // Highest share generation ever issued. It survives record pruning so a link can never
    // be revived by re-creating the same id and secret.
    #[serde(default, skip_serializing_if = "is_zero")]
    share_generation: u64,
    #[serde(default)]
    webhooks: Records<channels::WebhookSpec>,
    #[serde(default)]
    webhook_events: Records<channels::WebhookEvent>,
    #[serde(default, skip_serializing_if = "is_zero")]
    webhook_event_sequence: u64,
    #[serde(default)]
    channels: Records<channels::ChannelSpec>,
    #[serde(default)]
    channel_inbound: Records<channels::ChannelInboundMessage>,
    #[serde(default)]
    channel_replies: Records<channels::ChannelReply>,
    // Persisted in dedicated `vs:{account_id}/{object_id}` SQLite rows outside the 16 MiB
    // JSON State snapshot quota (`#[serde(skip)]`).
    #[serde(skip)]
    vault_sync_envelopes: Records<vault_sync::VaultSyncRecord>,
    // Monotonic version floor remembered across envelope deletion so re-creating an object_id
    // never drops below prior client rollback checkpoints.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) vault_sync_version_floors: std::collections::BTreeMap<String, u64>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Account {
    fn new(admin_hash: SecretHash) -> Self {
        Self {
            admin_hash,
            recovery: None,
            devices: Records::new(),
            cursor: 0,
            objects: Records::new(),
            newtab_shortcuts: None,
            memory_copies: Records::new(),
            command_sequence: 0,
            commands: Records::new(),
            shares: Records::new(),
            share_generation: 0,
            webhooks: Records::new(),
            webhook_events: Records::new(),
            webhook_event_sequence: 0,
            channels: Records::new(),
            channel_inbound: Records::new(),
            channel_replies: Records::new(),
            vault_sync_envelopes: Records::new(),
            vault_sync_version_floors: std::collections::BTreeMap::new(),
        }
    }

    /// Creates an immutable snapshot. `owner` is the creating device, or `None` for the admin.
    /// An identical retry returns the existing record (whatever its status) and never revives
    /// or reassigns it.
    pub fn create_share(
        &mut self,
        request: NewShare,
        owner: Option<&str>,
        now: u64,
    ) -> Result<(ShareView<'_>, bool), Failure> {
        if !(MIN_SHARE_TTL_SECONDS..=MAX_SHARE_TTL_SECONDS).contains(&request.ttl_seconds) {
            return Err(Failure::new(400, "invalid_ttl"));
        }
        if !valid_share_title(&request.title) {
            return Err(Failure::new(400, "invalid_title"));
        }
        check_share_messages(&request.messages)?;
        let content = share_content_hash(&request.title, &request.messages, request.ttl_seconds);
        // Drop records past retention and free the text of inactive ones.
        self.shares.retain(|_, share| !share.prunable(now));
        self.shares.modify_where(
            |share| !share.live(now) && !share.messages.is_empty(),
            |share| share.messages.clear(),
        );
        if let Some(existing) = self.shares.get(&request.id) {
            let same = existing.owner_device.as_deref() == owner
                && existing.secret_hash.matches(request.secret)
                && existing.content_hash.matches(content);
            if !same {
                return Err(Failure::new(409, "share_exists"));
            }
            return Ok((self.shares[&request.id].view(now), false));
        }
        if let Some(owner) = owner {
            if !self
                .devices
                .get(owner)
                .is_some_and(|device| !device.revoked)
            {
                return Err(Failure::unauthorized());
            }
        }
        let active = self.shares.values().filter(|share| share.live(now)).count();
        if active >= MAX_ACTIVE_SHARES || self.shares.len() >= MAX_SHARES {
            return Err(Failure::new(507, "share_capacity"));
        }
        // Older files have no counter; never go below a stored record's generation.
        let highest = self.shares.values().map(|share| share.generation).max();
        let generation = next_counter(highest.unwrap_or(0).max(self.share_generation))?;
        self.share_generation = generation;
        let id = request.id;
        self.shares.insert(
            id.clone(),
            Share {
                id: id.clone(),
                generation,
                owner_device: owner.map(str::to_owned),
                secret_hash: request.secret,
                content_hash: content,
                title: request.title,
                message_count: request.messages.len(),
                messages: request.messages,
                created_at: now,
                ttl_seconds: request.ttl_seconds,
                revoked_at: None,
            },
        );
        Ok((self.shares[&id].view(now), true))
    }

    /// Metadata only. `scope` limits the result to one device's own shares.
    pub fn shares(&self, scope: Option<&str>, now: u64) -> Vec<ShareView<'_>> {
        let mut shares: Vec<_> = self
            .shares
            .values()
            .filter(|share| share.visible_to(scope))
            .collect();
        shares.sort_unstable_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        shares.into_iter().map(|share| share.view(now)).collect()
    }

    pub fn revoke_share(
        &mut self,
        id: &str,
        scope: Option<&str>,
        now: u64,
    ) -> Result<(ShareView<'_>, bool), Failure> {
        let share = self
            .shares
            .get_mut(id)
            .filter(|share| share.visible_to(scope))
            .ok_or_else(Failure::not_found)?;
        let changed = share.revoked_at.is_none();
        if changed {
            share.revoked_at = Some(now);
            share.messages = Vec::new();
        }
        Ok((share.view(now), changed))
    }

    /// Reader lookup. The hash comparison always runs and every failure is indistinguishable.
    pub fn read_share(
        &self,
        id: &str,
        generation: u64,
        secret: SecretHash,
        now: u64,
    ) -> Option<ShareRead<'_>> {
        let found = self.shares.get(id);
        let stored = found.map_or(SecretHash([0; 32]), |share| share.secret_hash);
        let matched = stored.matches(secret);
        let live = found.is_some_and(|share| share.live(now) && share.generation == generation);
        let share = found.filter(|_| matched & live)?;
        Some(ShareRead {
            id: &share.id,
            generation: share.generation,
            title: &share.title,
            created_at: share.created_at,
            expires_at: share.expires_at(),
            messages: &share.messages,
        })
    }

    fn uses_secret(&self, hash: SecretHash) -> bool {
        self.admin_hash.matches(hash)
            || self
                .devices
                .values()
                .any(|device| device.hash.matches(hash))
            || self
                .recovery
                .as_ref()
                .is_some_and(|key| key.uses_secret(hash))
    }

    pub fn is_admin(&self, hash: SecretHash) -> bool {
        self.admin_hash.matches(hash)
    }

    pub fn is_device(&self, id: &str, hash: SecretHash) -> bool {
        self.devices
            .get(id)
            .is_some_and(|device| !device.revoked && device.hash.matches(hash))
    }

    pub fn device_retry(
        &self,
        id: &str,
        secret: SecretHash,
        label: &str,
        spki: Option<[u8; 32]>,
    ) -> Result<bool, Failure> {
        match self.devices.get(id) {
            Some(device) if device.revoked => Err(Failure::new(409, "device_revoked")),
            Some(device)
                if device.hash.matches(secret)
                    && device.label == label
                    && (spki.is_none() || device.cert_spki_sha256 == spki) =>
            {
                Ok(true)
            }
            Some(_) => Err(Failure::new(409, "device_exists")),
            None => Ok(false),
        }
    }

    pub fn register_device(
        &mut self,
        id: &str,
        secret: SecretHash,
        label: String,
        spki: Option<[u8; 32]>,
    ) -> Result<(), Failure> {
        if !valid_label(&label) {
            return Err(Failure::new(400, "invalid_label"));
        }
        if self.devices.len() >= MAX_DEVICES {
            return Err(Failure::new(507, "device_capacity"));
        }
        self.devices.insert(
            id.to_owned(),
            Device {
                hash: secret,
                label,
                revoked: false,
                cert_spki_sha256: spki,
            },
        );
        Ok(())
    }

    pub fn device_spki(&self, id: &str) -> Option<[u8; 32]> {
        self.devices.get(id).and_then(|d| d.cert_spki_sha256)
    }

    pub fn all_objects(&self) -> impl Iterator<Item = &Object> {
        self.objects.values()
    }

    pub fn object_value(&self, id: &str) -> Option<&Value> {
        self.objects.get(id).and_then(|obj| obj.value.as_ref())
    }

    pub fn devices(&self) -> impl Iterator<Item = DeviceView<'_>> {
        self.devices.iter().map(|(id, device)| DeviceView {
            id,
            label: &device.label,
            revoked: device.revoked,
        })
    }

    pub fn revoked_devices_with_spki(&self) -> impl Iterator<Item = (&str, Option<[u8; 32]>)> {
        self.devices.iter().filter_map(|(id, device)| {
            if device.revoked {
                Some((id.as_str(), device.cert_spki_sha256))
            } else {
                None
            }
        })
    }

    pub fn revoke_device(&mut self, id: &str, now: u64) -> Result<bool, Failure> {
        let device = self.devices.get_mut(id).ok_or_else(Failure::not_found)?;
        if device.revoked {
            return Ok(false);
        }
        device.revoked = true;
        self.commands.modify_where(
            |command| command.target == id && command.finished.is_none(),
            |command| command.finished = Some(Finished::Cancelled { at: now }),
        );
        Ok(true)
    }

    pub fn object(&self, id: &str) -> Result<&Object, Failure> {
        self.objects.get(id).ok_or_else(Failure::not_found)
    }

    pub fn newtab_shortcuts(&self) -> NewtabShortcutsView<'_> {
        let record = self.newtab_shortcuts.as_ref();
        NewtabShortcutsView {
            id: NEWTAB_SHORTCUTS_ID,
            version: record.map_or(0, |record| record.version),
            deleted: record.is_some_and(|record| record.value.is_none()),
            value: record.and_then(|record| record.value.as_ref()),
        }
    }

    pub fn write_newtab_shortcuts(
        &mut self,
        expected: u64,
        value: Option<NewtabShortcutsValue>,
    ) -> Result<(NewtabShortcutsView<'_>, bool), Failure> {
        if value.is_none() && expected == 0 {
            return Err(Failure::new(400, "invalid_version"));
        }
        if value.as_ref().is_some_and(|value| !value.valid()) {
            return Err(Failure::new(400, "invalid_shortcuts"));
        }
        let current = self.newtab_shortcuts();
        let version = current.version;
        check_version(version, expected)?;
        if value.is_none() && current.deleted {
            return Ok((self.newtab_shortcuts(), false));
        }
        self.newtab_shortcuts = Some(Arc::new(NewtabShortcutsRecord {
            version: next_counter(version)?,
            value,
        }));
        Ok((self.newtab_shortcuts(), true))
    }

    /// One keyset page (id ascending, strictly after `after`) of live bookmark and bookmark-folder
    /// objects. Only bounded metadata is returned; values are read through `object`. Tombstones and
    /// every other object type are skipped, and `next_after` appears only when another copy exists.
    pub fn bookmark_copies(&self, after: Option<&str>) -> BookmarkCopies<'_> {
        let start = after.map_or(Bound::Unbounded, Bound::Excluded);
        let matches = self
            .objects
            .range::<str, _>((start, Bound::Unbounded))
            .filter_map(|(_, object)| bookmark_copy(object));
        let (copies, next_after) = take_page(matches, |copy| copy.id);
        BookmarkCopies { copies, next_after }
    }

    /// One keyset page of live saved tab groups, ascending by transfer ID strictly after `after`
    /// (also a transfer ID). Only objects in the `naru-tabgroup-` namespace whose value is a
    /// fully valid group are listed; the page carries name, color, tab count and version, never
    /// a web address. Tombstones, other kinds and malformed groups are skipped.
    pub fn tab_group_copies(&self, after: Option<&str>) -> TabGroupCopies<'_> {
        // A cursor key always sorts after the bare prefix, so it never starts before the namespace.
        let start = match after {
            Some(transfer) => Bound::Excluded(format!("{TAB_GROUP_PREFIX}{transfer}")),
            None => Bound::Included(TAB_GROUP_PREFIX.to_owned()),
        };
        let matches = self
            .objects
            .range::<String, _>((start, Bound::Unbounded))
            .take_while(|(id, _)| id.starts_with(TAB_GROUP_PREFIX))
            .filter_map(|(_, object)| tab_group_copy(object));
        let (copies, next_after) = take_page(matches, |copy| copy.id);
        TabGroupCopies { copies, next_after }
    }

    pub fn write_object(
        &mut self,
        id: &str,
        expected: u64,
        value: Option<Value>,
    ) -> Result<(&Object, bool), Failure> {
        if value.as_ref().is_some_and(|value| !valid_value(value)) {
            return Err(Failure::new(413, "value_too_large"));
        }
        let existing = self.objects.get(id);
        let current = existing.map_or(0, |object| object.version);
        check_version(current, expected)?;
        if value.is_none() && existing.is_some_and(|object| object.deleted) {
            return Ok((self.object(id)?, false));
        }
        if current == 0 && self.objects.len() >= MAX_OBJECTS {
            return Err(Failure::new(507, "object_capacity"));
        }
        let version = next_counter(current)?;
        let cursor = next_counter(self.cursor)?;
        self.objects.insert(
            id.to_owned(),
            Object {
                id: id.to_owned(),
                version,
                cursor,
                deleted: value.is_none(),
                value,
            },
        );
        self.cursor = cursor;
        Ok((self.object(id)?, true))
    }

    pub fn changes(&self, after: u64, limit: usize) -> Result<Changes<'_>, Failure> {
        if after > self.cursor {
            let mut failure = Failure::new(400, "cursor_ahead");
            failure.current_cursor = Some(self.cursor);
            return Err(failure);
        }
        let mut objects: Vec<_> = self
            .objects
            .values()
            .filter(|object| object.cursor > after)
            .collect();
        objects.sort_unstable_by_key(|object| object.cursor);
        let mut bytes = 0;
        let included = objects
            .iter()
            .take(limit)
            .take_while(|object| {
                bytes += serde_json::to_vec(object).map_or(MAX_VALUE_BYTES, |value| value.len());
                bytes <= 256 * 1024
            })
            .count();
        let has_more = objects.len() > included;
        objects.truncate(included);
        let next_cursor = objects.last().map_or(after, |object| object.cursor);
        Ok(Changes {
            next_cursor,
            has_more,
            objects,
        })
    }

    pub fn enqueue(
        &mut self,
        id: &str,
        target: String,
        payload: Value,
        now: u64,
    ) -> Result<(CommandView<'_>, bool), Failure> {
        if !valid_value(&payload) {
            return Err(Failure::new(413, "value_too_large"));
        }
        if let Some(existing) = self
            .commands
            .get(id)
            .filter(|command| !command.prunable(now))
        {
            if existing.target != target || existing.payload != payload {
                return Err(Failure::new(409, "command_exists"));
            }
            return Ok((self.command(id, None, now)?, false));
        }
        if !self
            .devices
            .get(&target)
            .is_some_and(|device| !device.revoked)
        {
            return Err(Failure::new(404, "target_device_unavailable"));
        }
        self.commands.retain(|_, command| !command.prunable(now));
        if self.commands.len() >= MAX_COMMANDS {
            return Err(Failure::new(507, "command_capacity"));
        }
        let active = self.commands.values().filter(|command| {
            command.target == target && command.finished.is_none() && !command.expired(now)
        });
        if active.count() >= MAX_DEVICE_QUEUE {
            return Err(Failure::new(507, "device_queue_capacity"));
        }
        let sequence = next_counter(self.command_sequence)?;
        self.commands.insert(
            id.to_owned(),
            Command {
                id: id.to_owned(),
                target,
                sequence,
                payload,
                created_at: now,
                lease: None,
                finished: None,
            },
        );
        self.command_sequence = sequence;
        Ok((self.command(id, None, now)?, true))
    }

    pub fn claim(
        &mut self,
        device: &str,
        claim_id: &str,
        now: u64,
    ) -> Result<(Option<CommandView<'_>>, bool), Failure> {
        let previous = self
            .commands
            .values()
            .find(|command| {
                command.target == device
                    && command
                        .lease
                        .as_ref()
                        .is_some_and(|lease| lease.claim_id == claim_id)
            })
            .map(|command| command.id.clone());
        if let Some(id) = previous {
            return Ok((Some(self.command(&id, Some(device), now)?), false));
        }
        let Some(id) = self
            .commands
            .values()
            .filter(|command| {
                command.target == device && command.lease.is_none() && command.finished.is_none()
            })
            .min_by_key(|command| command.sequence)
            .map(|command| command.id.clone())
        else {
            return Ok((None, false));
        };
        let command = self.commands.get_mut(&id).expect("selected command");
        command.lease = Some(Lease {
            claim_id: claim_id.to_owned(),
            expires_at: now.saturating_add(LEASE_SECONDS),
        });
        Ok((Some(command.view(now)), true))
    }

    pub fn command(
        &self,
        id: &str,
        device: Option<&str>,
        now: u64,
    ) -> Result<CommandView<'_>, Failure> {
        self.commands
            .get(id)
            .filter(|command| device.is_none_or(|device| command.target == device))
            .map(|command| command.view(now))
            .ok_or_else(Failure::not_found)
    }

    pub fn complete(
        &mut self,
        id: &str,
        device: &str,
        claim_id: &str,
        result: Value,
        now: u64,
    ) -> Result<(CommandView<'_>, bool), Failure> {
        if !valid_value(&result) {
            return Err(Failure::new(413, "value_too_large"));
        }
        let command = self
            .commands
            .get_mut(id)
            .filter(|command| command.target == device)
            .ok_or_else(Failure::not_found)?;
        let Some(lease) = command
            .lease
            .as_ref()
            .filter(|lease| lease.claim_id == claim_id)
        else {
            return Err(Failure::new(409, "lease_mismatch"));
        };
        match &command.finished {
            Some(Finished::Completed {
                result: previous, ..
            }) if *previous == result => {
                return Ok((command.view(now), false));
            }
            Some(_) => return Err(Failure::new(409, "command_finished")),
            None if now >= lease.expires_at => return Err(Failure::new(409, "lease_expired")),
            None => {}
        }
        command.finished = Some(Finished::Completed { result, at: now });
        Ok((command.view(now), true))
    }

    pub fn cancel(&mut self, id: &str, now: u64) -> Result<(CommandView<'_>, bool), Failure> {
        let command = self.commands.get_mut(id).ok_or_else(Failure::not_found)?;
        match command.finished {
            Some(Finished::Cancelled { .. }) => return Ok((command.view(now), false)),
            Some(Finished::Completed { .. }) => return Err(Failure::new(409, "command_finished")),
            None => {}
        }
        command.finished = Some(Finished::Cancelled { at: now });
        Ok((command.view(now), true))
    }

    fn valid(&self) -> bool {
        self.devices.len() <= MAX_DEVICES
            && self.objects.len() <= MAX_OBJECTS
            && self.commands.len() <= MAX_COMMANDS
            && self
                .devices
                .iter()
                .all(|(id, device)| valid_id(id) && valid_label(&device.label))
            && self.valid_objects()
            && self.valid_memory_copies()
            && self.newtab_shortcuts.as_ref().is_none_or(|record| {
                record.version > 0
                    && record
                        .value
                        .as_ref()
                        .is_none_or(NewtabShortcutsValue::valid)
            })
            && self.valid_commands()
            && self.valid_shares()
            && self.valid_channels()
    }

    fn valid_shares(&self) -> bool {
        self.shares.len() <= MAX_SHARES
            && self.shares.iter().all(|(id, share)| {
                valid_id(id)
                    && *id == share.id
                    && share.generation <= self.share_generation
                    && share
                        .owner_device
                        .as_ref()
                        .is_none_or(|device| self.devices.contains_key(device))
                    && valid_share_title(&share.title)
                    && (MIN_SHARE_TTL_SECONDS..=MAX_SHARE_TTL_SECONDS).contains(&share.ttl_seconds)
                    && share.revoked_at.is_none_or(|at| at >= share.created_at)
                    && share.message_count <= MAX_SHARE_MESSAGES
                    && (share.messages.is_empty()
                        || (share.messages.len() == share.message_count
                            && check_share_messages(&share.messages).is_ok()))
            })
    }

    fn valid_objects(&self) -> bool {
        let mut cursors = BTreeSet::new();
        self.objects.iter().all(|(id, object)| {
            valid_id(id)
                && *id == object.id
                && object.version > 0
                && object.version <= object.cursor
                && object.cursor <= self.cursor
                && cursors.insert(object.cursor)
                && object.deleted == object.value.is_none()
                && object.value.as_ref().is_none_or(valid_value)
        }) && cursors.last().copied().unwrap_or(0) == self.cursor
    }

    fn valid_commands(&self) -> bool {
        let mut sequences = BTreeSet::new();
        let mut claims = BTreeSet::new();
        self.commands.iter().all(|(id, command)| {
            valid_id(id)
                && *id == command.id
                && command.sequence > 0
                && command.sequence <= self.command_sequence
                && sequences.insert(command.sequence)
                && valid_value(&command.payload)
                && self
                    .devices
                    .get(&command.target)
                    .is_some_and(|device| !device.revoked || command.finished.is_some())
                && command.lease.as_ref().is_none_or(|lease| {
                    valid_id(&lease.claim_id) && claims.insert((&command.target, &lease.claim_id))
                })
                && match &command.finished {
                    Some(Finished::Completed { result, at }) => {
                        valid_value(result)
                            && command
                                .lease
                                .as_ref()
                                .is_some_and(|lease| *at < lease.expires_at)
                    }
                    _ => true,
                }
        })
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareRole {
    User,
    Assistant,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShareMessage {
    pub role: ShareRole,
    pub text: String,
}

pub struct NewShare {
    pub id: String,
    pub secret: SecretHash,
    pub ttl_seconds: u64,
    pub title: String,
    pub messages: Vec<ShareMessage>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Share {
    id: String,
    // Missing in files from before generations existed.
    #[serde(default)]
    generation: u64,
    owner_device: Option<String>,
    secret_hash: SecretHash,
    content_hash: SecretHash,
    title: String,
    message_count: usize,
    // Emptied once the share is revoked or expired; the hashes keep retries idempotent.
    messages: Vec<ShareMessage>,
    created_at: u64,
    ttl_seconds: u64,
    revoked_at: Option<u64>,
}

impl Share {
    fn expires_at(&self) -> u64 {
        self.created_at.saturating_add(self.ttl_seconds)
    }

    // Expired exactly at `expires_at`, like command leases.
    fn live(&self, now: u64) -> bool {
        self.revoked_at.is_none() && now < self.expires_at()
    }

    fn prunable(&self, now: u64) -> bool {
        let ended = self
            .revoked_at
            .map_or(self.expires_at(), |at| at.min(self.expires_at()));
        now >= ended.saturating_add(SHARE_RETENTION_SECONDS)
    }

    fn visible_to(&self, scope: Option<&str>) -> bool {
        scope.is_none_or(|device| self.owner_device.as_deref() == Some(device))
    }

    fn view(&self, now: u64) -> ShareView<'_> {
        ShareView {
            id: &self.id,
            generation: self.generation,
            title: &self.title,
            owner_device: self.owner_device.as_deref(),
            message_count: self.message_count,
            created_at: self.created_at,
            expires_at: self.expires_at(),
            status: if self.revoked_at.is_some() {
                "revoked"
            } else if self.live(now) {
                "active"
            } else {
                "expired"
            },
            revoked_at: self.revoked_at,
        }
    }
}

#[derive(Serialize)]
pub struct ShareView<'a> {
    id: &'a str,
    generation: u64,
    title: &'a str,
    owner_device: Option<&'a str>,
    message_count: usize,
    created_at: u64,
    expires_at: u64,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<u64>,
}

#[derive(Serialize)]
pub struct ShareRead<'a> {
    id: &'a str,
    generation: u64,
    title: &'a str,
    created_at: u64,
    expires_at: u64,
    messages: &'a [ShareMessage],
}

fn valid_share_title(title: &str) -> bool {
    !title.trim().is_empty()
        && title.len() <= MAX_SHARE_TITLE_BYTES
        && !title.chars().any(char::is_control)
}

fn check_share_messages(messages: &[ShareMessage]) -> Result<(), Failure> {
    if messages.is_empty() {
        return Err(Failure::new(400, "invalid_messages"));
    }
    if messages.len() > MAX_SHARE_MESSAGES {
        return Err(Failure::new(413, "share_too_large"));
    }
    let mut total = 0usize;
    for message in messages {
        let text = &message.text;
        if text.trim().is_empty()
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(Failure::new(400, "invalid_messages"));
        }
        if text.len() > MAX_SHARE_MESSAGE_BYTES {
            return Err(Failure::new(413, "share_too_large"));
        }
        total += text.len();
    }
    if total > MAX_SHARE_TEXT_BYTES {
        return Err(Failure::new(413, "share_too_large"));
    }
    Ok(())
}

fn share_content_hash(title: &str, messages: &[ShareMessage], ttl: u64) -> SecretHash {
    let bytes = serde_json::to_vec(&(title, messages, ttl)).unwrap_or_default();
    SecretHash(Sha256::digest(bytes).into())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Device {
    hash: SecretHash,
    label: String,
    revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cert_spki_sha256: Option<[u8; 32]>,
}

#[derive(Serialize)]
pub struct DeviceView<'a> {
    id: &'a str,
    label: &'a str,
    revoked: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Object {
    id: String,
    version: u64,
    cursor: u64,
    deleted: bool,
    #[serde(
        default,
        deserialize_with = "read_object_value",
        skip_serializing_if = "Option::is_none"
    )]
    value: Option<Value>,
}

impl Object {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    pub fn deleted(&self) -> bool {
        self.deleted
    }

    pub fn value(&self) -> Option<&Value> {
        self.value.as_ref()
    }
}

// A present JSON null is a valid live value. Tombstones omit the field entirely.
fn read_object_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NewtabShortcutsRecord {
    version: u64,
    value: Option<NewtabShortcutsValue>,
}

#[derive(Serialize)]
pub struct NewtabShortcutsView<'a> {
    id: &'static str,
    version: u64,
    deleted: bool,
    value: Option<&'a NewtabShortcutsValue>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewtabShortcutsValue {
    kind: String,
    links: Vec<NewtabShortcut>,
}

impl NewtabShortcutsValue {
    fn valid(&self) -> bool {
        let mut urls = BTreeSet::new();
        self.kind == NEWTAB_SHORTCUTS_KIND
            && (1..=MAX_NEWTAB_SHORTCUTS).contains(&self.links.len())
            && self.links.iter().all(|link| {
                // Match the whitespace trimmed by JavaScript String.prototype.trim.
                let title = link.title.trim_matches(|c: char| {
                    (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}'
                });
                title == link.title
                    && (1..=MAX_NEWTAB_TITLE_UNITS).contains(&title.encode_utf16().count())
                    && link.url.encode_utf16().count() <= MAX_NEWTAB_URL_UNITS
                    && web_url(&link.url).is_some_and(|url| {
                        url.as_str().encode_utf16().count() <= MAX_NEWTAB_URL_UNITS
                            && urls.insert(url)
                    })
            })
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NewtabShortcut {
    title: String,
    url: String,
}

fn bookmark_copy(object: &Object) -> Option<BookmarkCopy<'_>> {
    if object.deleted {
        return None;
    }
    let value = object.value.as_ref()?;
    let kind = match value.get("kind")?.as_str()? {
        BOOKMARK_KIND => "bookmark",
        FOLDER_KIND => "folder",
        _ => return None,
    };
    let title = value.get("title").and_then(Value::as_str).unwrap_or("");
    Some(BookmarkCopy {
        id: &object.id,
        version: object.version,
        kind,
        title: title.chars().take(MAX_COPY_TITLE_CHARS).collect(),
    })
}

/// Takes up to `MAX_COPY_PAGE` matches. The cursor is returned only when at least one more match
/// exists, so an exactly full last page never advertises an empty next page.
fn take_page<'a, T>(
    mut matches: impl Iterator<Item = T>,
    id_of: impl Fn(&T) -> &'a str,
) -> (Vec<T>, Option<&'a str>) {
    let mut page = Vec::new();
    while page.len() < MAX_COPY_PAGE {
        match matches.next() {
            Some(item) => page.push(item),
            None => break,
        }
    }
    let next_after = if page.len() == MAX_COPY_PAGE && matches.next().is_some() {
        page.last().map(&id_of)
    } else {
        None
    };
    (page, next_after)
}

pub(crate) fn valid_transfer_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (3..=40).contains(&bytes.len())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase() || *byte == b'-')
        && bytes.first() != Some(&b'-')
        && bytes.last() != Some(&b'-')
}

/// A saved tab group web address as the browser stores it: bounded http(s) without credentials.
fn valid_group_url(value: &Value) -> bool {
    let Some(url) = value.as_str() else {
        return false;
    };
    if url.encode_utf16().count() > MAX_GROUP_URL_UNITS {
        return false;
    }
    web_url(url).is_some_and(|parsed| parsed.as_str() == url)
}

fn web_url(url: &str) -> Option<url::Url> {
    url::Url::parse(url).ok().filter(|parsed| {
        matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none()
    })
}

/// Lists a live saved tab group only when its value is exactly what the browser would accept:
/// the five known keys, bounded text, a known color, 1..=100 tabs holding only valid addresses,
/// and a total size within the transfer bound.
fn tab_group_copy(object: &Object) -> Option<TabGroupCopy<'_>> {
    if object.deleted {
        return None;
    }
    let id = object.id.strip_prefix(TAB_GROUP_PREFIX)?;
    if !valid_transfer_id(id) {
        return None;
    }
    let value = object.value.as_ref()?.as_object()?;
    if value.len() != 5 || value.get("kind")?.as_str()? != TAB_GROUP_KIND {
        return None;
    }
    let name = value.get("name")?.as_str()?;
    let title = value.get("title")?.as_str()?;
    let color = *TAB_GROUP_COLORS
        .iter()
        .find(|color| Some(**color) == value.get("color").and_then(Value::as_str))?;
    let tabs = value.get("tabs")?.as_array()?;
    if name.trim() != name
        || name.is_empty()
        || name.encode_utf16().count() > MAX_GROUP_NAME_UNITS
        || title.encode_utf16().count() > MAX_GROUP_TITLE_UNITS
        || !(1..=MAX_GROUP_TABS).contains(&tabs.len())
        || !tabs.iter().all(|tab| {
            tab.as_object()
                .is_some_and(|tab| tab.len() == 1 && tab.get("url").is_some_and(valid_group_url))
        })
        || serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > MAX_GROUP_WIRE_BYTES)
    {
        return None;
    }
    Some(TabGroupCopy {
        id,
        version: object.version,
        title: name,
        color,
        tab_count: tabs.len(),
    })
}

#[derive(Serialize)]
pub struct TabGroupCopy<'a> {
    id: &'a str,
    version: u64,
    title: &'a str,
    color: &'static str,
    tab_count: usize,
}

#[derive(Serialize)]
pub struct TabGroupCopies<'a> {
    copies: Vec<TabGroupCopy<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_after: Option<&'a str>,
}

#[derive(Serialize)]
pub struct BookmarkCopy<'a> {
    id: &'a str,
    version: u64,
    kind: &'static str,
    title: String,
}

#[derive(Serialize)]
pub struct BookmarkCopies<'a> {
    copies: Vec<BookmarkCopy<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_after: Option<&'a str>,
}

#[derive(Serialize)]
pub struct Changes<'a> {
    next_cursor: u64,
    has_more: bool,
    objects: Vec<&'a Object>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Command {
    id: String,
    target: String,
    sequence: u64,
    payload: Value,
    created_at: u64,
    lease: Option<Lease>,
    finished: Option<Finished>,
}

impl Command {
    fn expired(&self, now: u64) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| now >= lease.expires_at)
    }

    fn prunable(&self, now: u64) -> bool {
        let terminal_at = match &self.finished {
            Some(Finished::Completed { at, .. } | Finished::Cancelled { at }) => Some(*at),
            None => self.lease.as_ref().map(|lease| lease.expires_at),
        };
        terminal_at.is_some_and(|at| now.saturating_sub(at) >= COMMAND_RETENTION_SECONDS)
    }

    fn view(&self, now: u64) -> CommandView<'_> {
        let (status, finished_at, result) = match &self.finished {
            Some(Finished::Completed { at, result }) => ("completed", Some(*at), Some(result)),
            Some(Finished::Cancelled { at }) => ("cancelled", Some(*at), None),
            None if self.expired(now) => ("expired", None, None),
            None if self.lease.is_some() => ("claimed", None, None),
            None => ("queued", None, None),
        };
        CommandView {
            id: &self.id,
            target: &self.target,
            payload: &self.payload,
            created_at: self.created_at,
            status,
            lease: self.lease.as_ref(),
            finished_at,
            result,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    claim_id: String,
    expires_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Finished {
    Completed { result: Value, at: u64 },
    Cancelled { at: u64 },
}

#[derive(Serialize)]
pub struct CommandView<'a> {
    id: &'a str,
    target: &'a str,
    payload: &'a Value,
    created_at: u64,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    lease: Option<&'a Lease>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a Value>,
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 80 && !label.chars().any(char::is_control)
}

fn valid_value(value: &Value) -> bool {
    // Reserve nesting depth for the snapshot envelope and API response.
    fn within_depth(value: &Value, remaining: usize) -> bool {
        if remaining == 0 {
            return false;
        }
        match value {
            Value::Object(values) => values
                .values()
                .all(|value| within_depth(value, remaining - 1)),
            Value::Array(values) => values
                .iter()
                .all(|value| within_depth(value, remaining - 1)),
            _ => true,
        }
    }
    within_depth(value, 64)
        && serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_VALUE_BYTES)
}

fn next_counter(counter: u64) -> Result<u64, Failure> {
    counter
        .checked_add(1)
        .ok_or_else(|| Failure::new(507, "counter_capacity"))
}

fn check_version(current: u64, expected: u64) -> Result<(), Failure> {
    if current == expected {
        return Ok(());
    }
    let mut failure = Failure::new(409, "version_conflict");
    failure.current_version = Some(current);
    Err(failure)
}
