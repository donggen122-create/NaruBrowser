//! Approval-gated payment spending policy and tamper-evident SHA-256 hash-chained ledger.
//!
//! Persists strictly non-secret card metadata and spending history to
//! `<profile>/naru/payment.policy.json` with NTFS `PROTECTED_DACL`, anti-reparse,
//! and anti-hardlink enforcement. Never accepts or stores PAN or CVC/CVV data.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::Url;
use uuid::Uuid;

static PROFILE_PAYMENT_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
    OnceLock::new();

fn profile_payment_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
    let key = super::profile_lock_key(profile_dir);
    let map = PROFILE_PAYMENT_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

pub const PAYMENT_POLICY_FILE: &str = "payment.policy.json";
pub const PAYMENT_SCHEMA_VERSION: u8 = 1;
/// Strict 1-card-only policy guard: at most one payment card policy may be registered.
pub const MAX_CARDS: usize = 1;
pub const MAX_ALLOWED_MERCHANTS: usize = 32;
pub const MAX_LEDGER_ENTRIES: usize = 512;
pub const MAX_SEEN_CHECKOUT_IDS: usize = 512;
pub const APPROVAL_TTL_SECS: u64 = 180;
pub const MAX_POLICY_FILE_BYTES: usize = 512 * 1024;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_CARD_ID_BYTES: usize = 64;
pub const MAX_CARD_LABEL_CHARS: usize = 64;
pub const MAX_ORIGIN_BYTES: usize = 256;
pub const MAX_REASON_CHARS: usize = 200;
pub const GENESIS_HASH_HEX: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

const LEDGER_HASH_DOMAIN: &[u8] = b"naru-payment-ledger-v1\0";
const REPARSE_POINT_ATTR: u32 = 0x0400;

/// Converts Unix epoch seconds to UTC `(year, month)` using Howard Hinnant's
/// proleptic Gregorian civil-from-days algorithm (zero external date crates).
pub fn unix_secs_to_year_month(unix_secs: i64) -> (i32, u8) {
    let (year, month, _) = unix_secs_to_year_month_day(unix_secs);
    (year, month)
}

/// Converts Unix epoch seconds to UTC `(year, month, day)` using Howard Hinnant's
/// proleptic Gregorian civil-from-days algorithm.
pub fn unix_secs_to_year_month_day(unix_secs: i64) -> (i32, u8, u8) {
    let days = unix_secs.div_euclid(86_400);
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64).saturating_add(era.saturating_mul(400));
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = y.saturating_add(i64::from(month <= 2));
    let year_i32 = i32::try_from(year).unwrap_or(if year < 0 { i32::MIN } else { i32::MAX });
    (year_i32, month, day)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardBrand {
    Visa,
    Mastercard,
    Amex,
    Discover,
    Jcb,
    UnionPay,
    Domestic,
    Other,
}

/// Strictly non-secret card metadata. Never contains PAN or CVC/CVV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardPolicy {
    pub card_id: String,
    pub label: String,
    pub last4: String,
    pub brand: CardBrand,
    pub exp_month: u8,
    pub exp_year: u16,
    pub currency: String,
    pub per_tx_limit_minor: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_limit_minor: Option<u64>,
    pub monthly_limit_minor: u64,
    pub allowed_merchants: Vec<String>,
    pub enabled: bool,
}

impl CardPolicy {
    /// Validates every field of the card policy, rejecting PAN-like labels (`>= 13` ASCII digits
    /// anywhere, even with invalid Luhn), control/BiDi characters, invalid `last4`, and non-HTTPS origins.
    pub fn validate(&self) -> Result<(), String> {
        validate_identifier(&self.card_id, "card_id")?;

        let label = self.label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_CARD_LABEL_CHARS
            || has_control_or_bidi(label)
        {
            return Err("카드 별칭은 제어·BiDi 문자 없이 1~64자로 입력해 주세요.".to_owned());
        }
        if count_ascii_digits(label) >= 13 || contains_possible_pan(label) {
            return Err(
                "카드 별칭에는 전체 카드 번호(PAN) 또는 13자리 이상의 숫자를 포함할 수 없습니다."
                    .to_owned(),
            );
        }

        if self.last4.len() != 4 || !self.last4.bytes().all(|b| b.is_ascii_digit()) {
            return Err("last4는 정확히 4자리 숫자여야 합니다.".to_owned());
        }
        if !(1..=12).contains(&self.exp_month) {
            return Err("유효기간 월(exp_month)은 1~12 사이여야 합니다.".to_owned());
        }
        if !(2025..=2099).contains(&self.exp_year) {
            return Err("유효기간 연도(exp_year)는 2025~2099 사이여야 합니다.".to_owned());
        }
        validate_currency(&self.currency)?;

        if self.per_tx_limit_minor == 0 {
            return Err("1회 결제 한도는 0보다 커야 합니다.".to_owned());
        }
        if self.monthly_limit_minor < self.per_tx_limit_minor {
            return Err("월간 결제 한도는 1회 결제 한도 이상이어야 합니다.".to_owned());
        }
        if let Some(daily) = self.daily_limit_minor {
            if daily < self.per_tx_limit_minor || daily > self.monthly_limit_minor {
                return Err(
                    "일간 결제 한도는 1회 한도 이상, 월간 한도 이하여야 합니다.".to_owned(),
                );
            }
        }
        if self.allowed_merchants.len() > MAX_ALLOWED_MERCHANTS {
            return Err(format!(
                "허용 가맹점은 최대 {MAX_ALLOWED_MERCHANTS}개까지 등록할 수 있습니다."
            ));
        }
        for raw_origin in &self.allowed_merchants {
            let canonical = canonicalize_https_origin(raw_origin)?;
            if canonical != *raw_origin {
                return Err(format!(
                    "허용 가맹점 오리진이 정규화 형식과 다릅니다: {raw_origin}"
                ));
            }
        }
        Ok(())
    }

    fn normalize(&mut self) -> Result<(), String> {
        self.card_id = self.card_id.trim().to_owned();
        self.label = self.label.trim().to_owned();
        self.last4 = self.last4.trim().to_owned();
        self.currency = self.currency.trim().to_ascii_uppercase();
        let mut normalized = Vec::with_capacity(self.allowed_merchants.len());
        for raw in &self.allowed_merchants {
            let canonical = canonicalize_https_origin(raw)?;
            if !normalized.contains(&canonical) {
                normalized.push(canonical);
            }
        }
        self.allowed_merchants = normalized;
        self.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerOutcome {
    ApprovalRequested,
    UserApproved,
    UserDenied,
    PolicyBlocked,
}

impl LedgerOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequested => "approval_requested",
            Self::UserApproved => "user_approved",
            Self::UserDenied => "user_denied",
            Self::PolicyBlocked => "policy_blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentLedgerEntry {
    pub seq: u64,
    pub checkout_id: String,
    pub card_id: String,
    pub merchant_origin: String,
    pub amount_minor: u64,
    pub currency: String,
    pub year_month: String,
    pub outcome: LedgerOutcome,
    pub reason: String,
    pub timestamp_unix: u64,
    pub prev_hash: String,
    pub entry_hash: String,
}

fn default_genesis_hash() -> String {
    GENESIS_HASH_HEX.to_owned()
}

/// Append-only, tamper-evident spending ledger capped at [`MAX_LEDGER_ENTRIES`] (512).
/// Supports explicit checkpoint rotation via [`PaymentPolicyStore::reset_ledger`] while
/// preserving verified daily/monthly spend accumulators and chain continuity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpendingLedger {
    pub entries: Vec<PaymentLedgerEntry>,
    pub chain_head_hash: String,
    pub next_seq: u64,
    #[serde(default)]
    pub daily_spent: BTreeMap<String, u64>,
    #[serde(default)]
    pub monthly_spent: BTreeMap<String, u64>,
    #[serde(default = "default_genesis_hash")]
    pub checkpoint_hash: String,
    #[serde(default)]
    pub checkpoint_seq: u64,
    #[serde(default)]
    pub carry_daily_spent: BTreeMap<String, u64>,
    #[serde(default)]
    pub carry_monthly_spent: BTreeMap<String, u64>,
}

impl Default for SpendingLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl SpendingLedger {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            chain_head_hash: GENESIS_HASH_HEX.to_owned(),
            next_seq: 1,
            daily_spent: BTreeMap::new(),
            monthly_spent: BTreeMap::new(),
            checkpoint_hash: GENESIS_HASH_HEX.to_owned(),
            checkpoint_seq: 0,
            carry_daily_spent: BTreeMap::new(),
            carry_monthly_spent: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn daily_spent_for(&self, card_id: &str, year_month_day: &str) -> u64 {
        let key = format!("{card_id}:{year_month_day}");
        self.daily_spent.get(&key).copied().unwrap_or(0)
    }

    pub fn monthly_spent_for(&self, card_id: &str, year_month: &str) -> u64 {
        let key = format!("{card_id}:{year_month}");
        self.monthly_spent.get(&key).copied().unwrap_or(0)
    }

    /// Appends one hash-chained ledger entry and updates daily/monthly totals using `checked_add`.
    /// Returns `Err("ledger_full")` when `entries.len() >= MAX_LEDGER_ENTRIES` without evicting old entries.
    #[allow(clippy::too_many_arguments)]
    pub fn append(
        &mut self,
        checkout_id: &str,
        card_id: &str,
        merchant_origin: &str,
        amount_minor: u64,
        currency: &str,
        outcome: LedgerOutcome,
        reason: &str,
        timestamp_unix: u64,
    ) -> Result<&PaymentLedgerEntry, String> {
        if self.entries.len() >= MAX_LEDGER_ENTRIES {
            return Err("ledger_full".to_owned());
        }
        validate_identifier(checkout_id, "checkout_id")?;
        validate_identifier(card_id, "card_id")?;
        let canonical_origin = canonicalize_https_origin(merchant_origin)?;
        validate_currency(currency)?;
        if reason.chars().count() > MAX_REASON_CHARS
            || has_control_or_bidi(reason)
            || count_ascii_digits(reason) >= 13
            || contains_possible_pan(reason)
        {
            return Err("원장 사유(reason) 형식이 올바르지 않습니다.".to_owned());
        }

        let ts_i64 = i64::try_from(timestamp_unix)
            .map_err(|_| "timestamp_unix 범위를 초과했습니다.".to_owned())?;
        let (year, month, day) = unix_secs_to_year_month_day(ts_i64);
        let year_month = format!("{year:04}-{month:02}");
        let year_month_day = format!("{year:04}-{month:02}-{day:02}");

        let next_seq_after = self
            .next_seq
            .checked_add(1)
            .ok_or_else(|| "원장 시퀀스가 오버플로되었습니다.".to_owned())?;

        // Pre-validate checked arithmetic before mutating any state.
        let daily_key = format!("{card_id}:{year_month_day}");
        let monthly_key = format!("{card_id}:{year_month}");
        let next_daily = if outcome == LedgerOutcome::UserApproved {
            let cur = self.daily_spent.get(&daily_key).copied().unwrap_or(0);
            Some(
                cur.checked_add(amount_minor)
                    .ok_or_else(|| "일간 결제 누계가 오버플로되었습니다.".to_owned())?,
            )
        } else {
            None
        };
        let next_monthly = if outcome == LedgerOutcome::UserApproved {
            let cur = self.monthly_spent.get(&monthly_key).copied().unwrap_or(0);
            Some(
                cur.checked_add(amount_minor)
                    .ok_or_else(|| "월간 결제 누계가 오버플로되었습니다.".to_owned())?,
            )
        } else {
            None
        };

        let seq = self.next_seq;
        let prev_hash = self.chain_head_hash.clone();
        let entry_hash = compute_entry_hash(
            &prev_hash,
            seq,
            checkout_id,
            card_id,
            &canonical_origin,
            amount_minor,
            currency,
            &year_month,
            outcome,
            reason,
            timestamp_unix,
        );

        let entry = PaymentLedgerEntry {
            seq,
            checkout_id: checkout_id.to_owned(),
            card_id: card_id.to_owned(),
            merchant_origin: canonical_origin,
            amount_minor,
            currency: currency.to_owned(),
            year_month,
            outcome,
            reason: reason.to_owned(),
            timestamp_unix,
            prev_hash,
            entry_hash: entry_hash.clone(),
        };

        self.entries.push(entry);
        self.chain_head_hash = entry_hash;
        self.next_seq = next_seq_after;
        if let Some(d) = next_daily {
            self.daily_spent.insert(daily_key, d);
        }
        if let Some(m) = next_monthly {
            self.monthly_spent.insert(monthly_key, m);
        }

        self.entries
            .last()
            .ok_or_else(|| "원장 항목 추가 후 조회에 실패했습니다.".to_owned())
    }

    /// Recomputes every entry hash from checkpoint/genesis and verifies daily/monthly spend totals match.
    pub fn verify_chain(&self) -> Result<(), String> {
        if self.entries.len() > MAX_LEDGER_ENTRIES {
            return Err("결제 원장 항목 수가 상한을 초과했습니다.".to_owned());
        }
        if self.checkpoint_hash.len() != 64
            || !self
                .checkpoint_hash
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("결제 원장 체크포인트 해시 형식이 올바르지 않습니다.".to_owned());
        }
        let mut expected_prev = self.checkpoint_hash.clone();
        let mut expected_seq = self
            .checkpoint_seq
            .checked_add(1)
            .ok_or_else(|| "원장 체크포인트 시퀀스 오버플로".to_owned())?;
        let mut recomputed_daily = self.carry_daily_spent.clone();
        let mut recomputed_monthly = self.carry_monthly_spent.clone();

        for entry in &self.entries {
            if entry.seq != expected_seq {
                return Err(format!(
                    "결제 원장 시퀀스 불일치: 기대값 {expected_seq}, 실제값 {}",
                    entry.seq
                ));
            }
            if entry.prev_hash != expected_prev {
                return Err(format!("결제 원장 체인 손상(prev_hash): seq={}", entry.seq));
            }
            if count_ascii_digits(&entry.reason) >= 13 || contains_possible_pan(&entry.reason) {
                return Err(format!("결제 원장에 PAN 의심 문자열이 포함되어 있습니다: seq={}", entry.seq));
            }
            let ts_i64 = i64::try_from(entry.timestamp_unix)
                .map_err(|_| "결제 원장 타임스탬프가 손상되었습니다.".to_owned())?;
            let (year, month, day) = unix_secs_to_year_month_day(ts_i64);
            let expected_ym = format!("{year:04}-{month:02}");
            if entry.year_month != expected_ym {
                return Err(format!("결제 원장 연월(year_month) 불일치: seq={}", entry.seq));
            }
            let recomputed = compute_entry_hash(
                &entry.prev_hash,
                entry.seq,
                &entry.checkout_id,
                &entry.card_id,
                &entry.merchant_origin,
                entry.amount_minor,
                &entry.currency,
                &entry.year_month,
                entry.outcome,
                &entry.reason,
                entry.timestamp_unix,
            );
            if entry.entry_hash != recomputed {
                return Err(format!("결제 원장 해시 변조 감지: seq={}", entry.seq));
            }

            if entry.outcome == LedgerOutcome::UserApproved {
                let daily_key = format!("{}:{year:04}-{month:02}-{day:02}", entry.card_id);
                let monthly_key = format!("{}:{}", entry.card_id, entry.year_month);
                let cur_d = recomputed_daily.get(&daily_key).copied().unwrap_or(0);
                let next_d = cur_d
                    .checked_add(entry.amount_minor)
                    .ok_or_else(|| "원장 일간 합계 오버플로".to_owned())?;
                recomputed_daily.insert(daily_key, next_d);

                let cur_m = recomputed_monthly.get(&monthly_key).copied().unwrap_or(0);
                let next_m = cur_m
                    .checked_add(entry.amount_minor)
                    .ok_or_else(|| "원장 월간 합계 오버플로".to_owned())?;
                recomputed_monthly.insert(monthly_key, next_m);
            }

            expected_prev = entry.entry_hash.clone();
            expected_seq = expected_seq
                .checked_add(1)
                .ok_or_else(|| "원장 시퀀스 오버플로".to_owned())?;
        }

        if self.chain_head_hash != expected_prev {
            return Err("결제 원장 헤드 해시(chain_head_hash)가 일치하지 않습니다.".to_owned());
        }
        if self.next_seq != expected_seq {
            return Err("결제 원장 next_seq가 일치하지 않습니다.".to_owned());
        }
        if self.daily_spent != recomputed_daily || self.monthly_spent != recomputed_monthly {
            return Err("결제 누계 맵과 원장 기록이 일치하지 않습니다.".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentPolicyStore {
    pub version: u8,
    pub cards: BTreeMap<String, CardPolicy>,
    pub seen_checkout_ids: Vec<String>,
    pub ledger: SpendingLedger,
}

impl Default for PaymentPolicyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PaymentPolicyStore {
    pub fn new() -> Self {
        Self {
            version: PAYMENT_SCHEMA_VERSION,
            cards: BTreeMap::new(),
            seen_checkout_ids: Vec::new(),
            ledger: SpendingLedger::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != PAYMENT_SCHEMA_VERSION {
            return Err(format!(
                "지원하지 않는 결제 정책 스키마 버전입니다: {}",
                self.version
            ));
        }
        if self.cards.len() > MAX_CARDS {
            return Err("1카드 전용 정책 위반: 카드는 최대 1개만 등록할 수 있습니다.".to_owned());
        }
        for (key, card) in &self.cards {
            if key != &card.card_id {
                return Err("카드 맵 키와 card_id가 일치하지 않습니다.".to_owned());
            }
            card.validate()?;
        }
        if self.seen_checkout_ids.len() > MAX_SEEN_CHECKOUT_IDS {
            return Err("처리된 checkout_id 목록이 상한을 초과했습니다.".to_owned());
        }
        for id in &self.seen_checkout_ids {
            validate_identifier(id, "seen_checkout_id")?;
        }
        self.ledger.verify_chain()
    }

    /// Rotates/checkpoints the spending ledger and clears `seen_checkout_ids` after verifying
    /// hash-chain integrity, while preserving verified daily/monthly spend accumulators and chain continuity.
    pub fn reset_ledger(&mut self) -> Result<(), String> {
        self.ledger.verify_chain()?;
        self.ledger.checkpoint_hash = self.ledger.chain_head_hash.clone();
        self.ledger.checkpoint_seq = self.ledger.next_seq.saturating_sub(1);
        self.ledger.carry_daily_spent = self.ledger.daily_spent.clone();
        self.ledger.carry_monthly_spent = self.ledger.monthly_spent.clone();
        self.ledger.entries.clear();
        self.seen_checkout_ids.clear();
        Ok(())
    }

    /// Inserts or updates the sole registered payment card policy (enforces 1-card-only limit).
    pub fn upsert_card(&mut self, mut card: CardPolicy) -> Result<(), String> {
        card.normalize()?;
        if !self.cards.contains_key(&card.card_id) && self.cards.len() >= MAX_CARDS {
            return Err(
                "card_limit_reached: 1카드 전용 정책에 따라 카드는 1개만 등록할 수 있습니다."
                    .to_owned(),
            );
        }
        self.cards.insert(card.card_id.clone(), card);
        Ok(())
    }

    pub fn delete_card(&mut self, card_id: &str) -> Result<bool, String> {
        validate_identifier(card_id, "card_id")?;
        Ok(self.cards.remove(card_id).is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutRequest {
    pub checkout_id: String,
    pub card_id: String,
    pub merchant_origin: String,
    pub amount_minor: u64,
    pub currency: String,
}

/// Policy evaluation decision. Intentionally has NO `AutoApprove` / `Allow` variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PaymentPolicyDecision {
    RequireUserApproval {
        checkout_id: String,
        card_id: String,
        card_label: String,
        last4: String,
        merchant_origin: String,
        amount_minor: u64,
        currency: String,
        remaining_monthly_minor: u64,
        expires_at_unix: u64,
    },
    Deny {
        code: &'static str,
        message: String,
    },
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() || matches!(ch.general_category(), GeneralCategory::Format))
}

fn count_ascii_digits(text: &str) -> usize {
    text.bytes().filter(u8::is_ascii_digit).count()
}

fn validate_identifier(raw: &str, field_name: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.len() > MAX_CARD_ID_BYTES
        || count_ascii_digits(raw) >= 13
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "{field_name}은(는) 1~{MAX_CARD_ID_BYTES}자의 영문·숫자(최대 12자리)·'-'·'_'만 허용됩니다."
        ));
    }
    Ok(())
}

fn validate_currency(raw: &str) -> Result<(), String> {
    if raw.len() != 3 || !raw.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("통화 코드는 대문자 ISO 4217 3자리(예: KRW, USD)여야 합니다.".to_owned());
    }
    Ok(())
}

/// Canonicalizes a strict `https://` merchant origin (rejects `http://`, userinfo, control/BiDi).
pub fn canonicalize_https_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ORIGIN_BYTES || has_control_or_bidi(trimmed) {
        return Err("가맹점 오리진이 비어 있거나 허용되지 않는 문자가 포함되어 있습니다.".to_owned());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "가맹점 오리진 URL을 해석할 수 없습니다.".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("결제 가맹점 오리진은 반드시 https:// 스킴이어야 합니다.".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("가맹점 오리진에 자격 증명(@)을 포함할 수 없습니다.".to_owned());
    }
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Err("가맹점 오리진에 호스트 이름이 없습니다.".to_owned());
    };
    let host_lower = host.to_ascii_lowercase();
    match parsed.port() {
        Some(0) => Err("결제 가맹점 오리진 포트가 올바르지 않습니다.".to_owned()),
        Some(port) if port != 443 => Ok(format!("https://{host_lower}:{port}")),
        _ => Ok(format!("https://{host_lower}")),
    }
}

fn is_valid_luhn(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d - b'0');
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Returns `true` if `text` contains a Luhn-valid 13..=19 digit run (contiguous or space/hyphen separated).
pub fn contains_possible_pan(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut digits = Vec::new();
            let mut j = i;
            let mut sep_run = 0usize;
            while j < bytes.len() {
                if bytes[j].is_ascii_digit() {
                    digits.push(bytes[j]);
                    j += 1;
                    sep_run = 0;
                } else if (bytes[j] == b' ' || bytes[j] == b'-') && sep_run == 0 {
                    sep_run = 1;
                    j += 1;
                } else {
                    break;
                }
            }
            if is_valid_luhn(&digits) {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn compute_entry_hash(
    prev_hash: &str,
    seq: u64,
    checkout_id: &str,
    card_id: &str,
    merchant_origin: &str,
    amount_minor: u64,
    currency: &str,
    year_month: &str,
    outcome: LedgerOutcome,
    reason: &str,
    timestamp_unix: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(LEDGER_HASH_DOMAIN);
    for field in [
        prev_hash,
        checkout_id,
        card_id,
        merchant_origin,
        currency,
        year_month,
        outcome.as_str(),
        reason,
    ] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update(seq.to_be_bytes());
    hasher.update(amount_minor.to_be_bytes());
    hasher.update(timestamp_unix.to_be_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Verifies the full SHA-256 hash chain and spend totals of `store`.
pub fn verify_ledger_chain(store: &PaymentPolicyStore) -> Result<(), String> {
    store.ledger.verify_chain()
}

/// Evaluates a checkout request against `store` at `now_unix` (UTC).
/// Never auto-approves; returns either `RequireUserApproval` or `Deny`.
pub fn evaluate_checkout(
    store: &PaymentPolicyStore,
    req: &CheckoutRequest,
    now_unix: u64,
) -> PaymentPolicyDecision {
    fn deny(code: &'static str, msg: impl Into<String>) -> PaymentPolicyDecision {
        PaymentPolicyDecision::Deny {
            code,
            message: msg.into(),
        }
    }

    if let Err(err) = store.validate() {
        return deny("policy_corrupted", err);
    }
    if store.ledger.len() >= MAX_LEDGER_ENTRIES {
        return deny(
            "ledger_full",
            "결제 원장이 최대 한도(512건)에 도달하여 더 이상 결제를 승인할 수 없습니다.",
        );
    }
    if store.seen_checkout_ids.len() >= MAX_SEEN_CHECKOUT_IDS {
        return deny(
            "checkout_history_full",
            "결제 요청 이력이 상한에 도달했습니다.",
        );
    }
    if let Err(err) = validate_identifier(&req.checkout_id, "checkout_id") {
        return deny("invalid_checkout_id", err);
    }
    if store.seen_checkout_ids.iter().any(|id| id == &req.checkout_id) {
        return deny("duplicate_checkout", "이미 처리된 결제 요청(checkout_id)입니다.");
    }
    if let Err(err) = validate_identifier(&req.card_id, "card_id") {
        return deny("invalid_card_id", err);
    }
    let canonical_origin = match canonicalize_https_origin(&req.merchant_origin) {
        Ok(origin) => origin,
        Err(err) => return deny("invalid_merchant_origin", err),
    };
    let req_currency = req.currency.trim().to_ascii_uppercase();
    if let Err(err) = validate_currency(&req_currency) {
        return deny("invalid_currency", err);
    }
    if req.amount_minor == 0 {
        return deny("invalid_amount", "결제 금액은 0보다 커야 합니다.");
    }

    let Some(card) = store.cards.get(&req.card_id) else {
        return deny("card_not_found", "등록된 결제 카드를 찾을 수 없습니다.");
    };
    if !card.enabled {
        return deny("card_disabled", "해당 결제 카드는 비활성화되어 있습니다.");
    }

    let Ok(ts_i64) = i64::try_from(now_unix) else {
        return deny("invalid_timestamp", "현재 시각 값이 올바르지 않습니다.");
    };
    let (now_year, now_month, now_day) = unix_secs_to_year_month_day(ts_i64);
    if (i32::from(card.exp_year), card.exp_month) < (now_year, now_month) {
        return deny("card_expired", "유효기간이 만료된 결제 카드입니다.");
    }
    if !card.allowed_merchants.iter().any(|m| m == &canonical_origin) {
        return deny(
            "merchant_not_allowed",
            "허용 가맹점 목록에 등록되지 않은 HTTPS 오리진입니다.",
        );
    }
    if card.currency != req_currency {
        return deny("currency_mismatch", "카드 허용 통화와 결제 통화가 일치하지 않습니다.");
    }
    if req.amount_minor > card.per_tx_limit_minor {
        return deny("per_tx_limit_exceeded", "1회 결제 한도를 초과했습니다.");
    }

    let year_month = format!("{now_year:04}-{now_month:02}");
    let year_month_day = format!("{now_year:04}-{now_month:02}-{now_day:02}");

    if let Some(daily_limit) = card.daily_limit_minor {
        let spent_today = store.ledger.daily_spent_for(&card.card_id, &year_month_day);
        let Some(next_today) = spent_today.checked_add(req.amount_minor) else {
            return deny("daily_limit_overflow", "일간 결제 누계 계산이 오버플로되었습니다.");
        };
        if next_today > daily_limit {
            return deny("daily_limit_exceeded", "일간 결제 한도를 초과했습니다.");
        }
    }

    let spent_month = store.ledger.monthly_spent_for(&card.card_id, &year_month);
    let Some(next_month) = spent_month.checked_add(req.amount_minor) else {
        return deny("monthly_limit_overflow", "월간 결제 누계 계산이 오버플로되었습니다.");
    };
    if next_month > card.monthly_limit_minor {
        return deny("monthly_limit_exceeded", "월간 결제 한도를 초과했습니다.");
    }

    let remaining_monthly_minor = card.monthly_limit_minor.saturating_sub(next_month);
    let expires_at_unix = now_unix.saturating_add(APPROVAL_TTL_SECS);

    PaymentPolicyDecision::RequireUserApproval {
        checkout_id: req.checkout_id.clone(),
        card_id: card.card_id.clone(),
        card_label: card.label.clone(),
        last4: card.last4.clone(),
        merchant_origin: canonical_origin,
        amount_minor: req.amount_minor,
        currency: card.currency.clone(),
        remaining_monthly_minor,
        expires_at_unix,
    }
}

fn policy_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(crate::shell_core::DATA_DIR_NAME)
}

fn policy_path(profile_dir: &Path) -> PathBuf {
    policy_dir(profile_dir).join(PAYMENT_POLICY_FILE)
}

fn verify_path_no_reparse(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("결제 정책 경로 메타데이터를 확인하지 못했습니다.".to_owned()),
    };
    if meta.file_type().is_symlink() {
        return Err("심볼릭 링크 경로는 보안상 허용되지 않습니다.".to_owned());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & REPARSE_POINT_ATTR) != 0 {
            return Err("리파스 포인트 경로는 보안상 허용되지 않습니다.".to_owned());
        }
    }
    Ok(())
}

fn verify_file_regular_and_unlinked(file: &File) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|_| "결제 정책 파일 메타데이터를 읽지 못했습니다.".to_owned())?;
    if !meta.is_file() {
        return Err("결제 정책 대상이 일반 파일이 아닙니다.".to_owned());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let ok = unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) };
        if ok.is_err() {
            return Err("결제 정책 파일 핸들 정보를 확인하지 못했습니다.".to_owned());
        }
        if (info.dwFileAttributes & REPARSE_POINT_ATTR) != 0 {
            return Err("결제 정책 파일이 리파스 포인트입니다.".to_owned());
        }
        if info.nNumberOfLinks > 1 {
            return Err("결제 정책 파일에 하드링크가 감지되어 거부되었습니다.".to_owned());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn open_regular_file_checked_for_read(path: &Path) -> Result<Option<File>, String> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use windows::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE},
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
            FILE_SHARE_READ, OPEN_EXISTING,
        },
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len().saturating_sub(1)].contains(&0) {
        return Err("결제 정책 경로에 NUL 문자가 포함되어 있습니다.".to_owned());
    }
    // SAFETY: `wide` is NUL-terminated UTF-16; `FILE_FLAG_OPEN_REPARSE_POINT` refuses symlinks/junctions.
    let handle = match unsafe {
        CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|code| err.code() == windows::core::HRESULT::from_win32(code.0))
            {
                return Ok(None);
            }
            return Err("결제 정책 파일을 열지 못했습니다.".to_owned());
        }
    };
    // SAFETY: `handle` is an owned Win32 handle moved into `File`.
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` handle and `info` pointer are valid.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| "결제 정책 파일 핸들 정보를 확인하지 못했습니다.".to_owned())?;
    if (info.dwFileAttributes & REPARSE_POINT_ATTR) != 0 {
        return Err("결제 정책 파일이 리파스 포인트입니다.".to_owned());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err("결제 정책 대상이 일반 파일이 아닙니다.".to_owned());
    }
    if info.nNumberOfLinks > 1 {
        return Err("결제 정책 파일에 하드링크가 감지되어 거부되었습니다.".to_owned());
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
fn open_regular_file_checked_for_read(path: &Path) -> Result<Option<File>, String> {
    verify_path_no_reparse(path)?;
    match File::open(path) {
        Ok(f) => {
            verify_file_regular_and_unlinked(&f)?;
            Ok(Some(f))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("결제 정책 파일을 열지 못했습니다.".to_owned()),
    }
}

fn load_payment_policy_raw(profile_dir: &Path) -> Result<PaymentPolicyStore, String> {
    let dir = policy_dir(profile_dir);
    verify_path_no_reparse(profile_dir)?;
    verify_path_no_reparse(&dir)?;
    let path = policy_path(profile_dir);
    verify_path_no_reparse(&path)?;

    let Some(file) = open_regular_file_checked_for_read(&path)? else {
        return Ok(PaymentPolicyStore::new());
    };
    verify_file_regular_and_unlinked(&file)?;

    let mut buf = Vec::new();
    file.take((MAX_POLICY_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|_| "결제 정책 파일을 읽지 못했습니다.".to_owned())?;
    if buf.len() > MAX_POLICY_FILE_BYTES {
        return Err("결제 정책 파일 크기가 허용 상한을 초과했습니다.".to_owned());
    }
    let store: PaymentPolicyStore = serde_json::from_slice(&buf)
        .map_err(|_| "결제 정책 파일 형식이 손상되었습니다.".to_owned())?;
    Ok(store)
}

/// Loads and integrity-verifies `<profile>/naru/payment.policy.json`.
pub fn load_payment_policy(profile_dir: &Path) -> Result<PaymentPolicyStore, String> {
    let store = load_payment_policy_raw(profile_dir)?;
    store.validate()?;
    Ok(store)
}

/// Atomically persists `<profile>/naru/payment.policy.json` with NTFS `PROTECTED_DACL`,
/// anti-reparse, and anti-hardlink protection.
pub fn save_payment_policy(profile_dir: &Path, store: &PaymentPolicyStore) -> Result<(), String> {
    store.validate()?;
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|_| "결제 정책 직렬화에 실패했습니다.".to_owned())?;
    if bytes.len() > MAX_POLICY_FILE_BYTES {
        return Err("결제 정책 데이터가 최대 저장 크기를 초과했습니다.".to_owned());
    }

    let dir = policy_dir(profile_dir);
    let target = policy_path(profile_dir);
    verify_path_no_reparse(profile_dir)?;
    verify_path_no_reparse(&dir)?;
    verify_path_no_reparse(&target)?;

    let _ = open_regular_file_checked_for_read(&target)?;

    let temp_name = format!("{PAYMENT_POLICY_FILE}.tmp-{}", Uuid::new_v4());

    #[cfg(windows)]
    {
        let abs_dir = std::path::absolute(&dir)
            .map_err(|_| "결제 정책 저장 경로를 확인하지 못했습니다.".to_owned())?;
        let held = crate::windows_security::prepare_private_directory(
            &abs_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|err| format!("결제 정책 폴더 보안 설정 실패: {err}"))?;
        let temp_path = held.path().join(&temp_name);
        let write_result = (|| -> Result<(), String> {
            let mut file = held
                .open_private_file(&temp_name, false)
                .map_err(|err| format!("결제 정책 임시 파일 생성 실패: {err}"))?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "결제 정책 임시 파일 기록에 실패했습니다.".to_owned())?;
            drop(file);
            let target_in_held = held.path().join(PAYMENT_POLICY_FILE);
            crate::ai_workspace::replace_file(&temp_path, &target_in_held)
                .map_err(|_| "결제 정책 파일 원자적 교체에 실패했습니다.".to_owned())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }

    #[cfg(not(windows))]
    {
        fs::create_dir_all(&dir)
            .map_err(|_| "결제 정책 폴더를 만들지 못했습니다.".to_owned())?;
        let temp_path = dir.join(&temp_name);
        let write_result = (|| -> Result<(), String> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|_| "결제 정책 임시 파일 생성에 실패했습니다.".to_owned())?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "결제 정책 임시 파일 기록에 실패했습니다.".to_owned())?;
            drop(file);
            crate::ai_workspace::replace_file(&temp_path, &target)
                .map_err(|_| "결제 정책 파일 교체에 실패했습니다.".to_owned())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }
}

/// Re-validates chain integrity & policy rules (closing TOCTOU), appends the user's explicit
/// approval or denial to the hash-chained ledger, and atomically persists the store.
fn record_checkout_decision_locked(
    profile_dir: &Path,
    req: &CheckoutRequest,
    approved: bool,
    now_unix: u64,
) -> Result<PaymentLedgerEntry, String> {
    let mut store = load_payment_policy(profile_dir)?;
    let decision = evaluate_checkout(&store, req, now_unix);
    let (checkout_id, card_id, merchant_origin, amount_minor, currency) = match decision {
        PaymentPolicyDecision::RequireUserApproval {
            checkout_id,
            card_id,
            merchant_origin,
            amount_minor,
            currency,
            ..
        } => (checkout_id, card_id, merchant_origin, amount_minor, currency),
        PaymentPolicyDecision::Deny { code, message } => {
            return Err(format!("{code}: {message}"));
        }
    };

    let (outcome, reason) = if approved {
        (LedgerOutcome::UserApproved, "user_explicitly_approved")
    } else {
        (LedgerOutcome::UserDenied, "user_explicitly_denied")
    };

    let entry = store
        .ledger
        .append(
            &checkout_id,
            &card_id,
            &merchant_origin,
            amount_minor,
            &currency,
            outcome,
            reason,
            now_unix,
        )?
        .clone();

    store.seen_checkout_ids.push(checkout_id);
    save_payment_policy(profile_dir, &store)?;
    Ok(entry)
}

/// Evaluates `req`, appends an approved or denied [`PaymentLedgerEntry`], updates daily/monthly spend,
/// records `checkout_id` against replay, and persists atomically under the per-profile lock.
pub fn record_checkout_decision(
    profile_dir: &Path,
    req: &CheckoutRequest,
    approved: bool,
    now_unix: u64,
) -> Result<PaymentLedgerEntry, String> {
    let profile_mutex = profile_payment_lock(profile_dir);
    let _guard = profile_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    record_checkout_decision_locked(profile_dir, req, approved, now_unix)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum PaymentPolicyRequest {
    List {},
    UpsertCard { card: CardPolicy },
    DeleteCard { card_id: String },
    EvaluateCheckout { request: CheckoutRequest },
    ConfirmCheckout { request: CheckoutRequest, approved: bool },
    VerifyLedger {},
    ResetLedger {},
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Local `/v1/payment-policy` JSON request handler for the Vault UI.
pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<serde_json::Value, String> {
    handle_request_at(profile_dir, body, current_unix_secs())
}

/// Deterministic timestamp variant of [`handle_request`] for testing and audit replay.
pub fn handle_request_at(
    profile_dir: &Path,
    body: &[u8],
    now_unix: u64,
) -> Result<serde_json::Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err("결제 정책 요청 크기가 허용 상한을 초과했습니다.".to_owned());
    }
    super::ensure_unlocked_if_enrolled(profile_dir, std::time::Instant::now())?;
    let req: PaymentPolicyRequest = serde_json::from_slice(body)
        .map_err(|_| "결제 정책 요청 형식이 올바르지 않거나 허용되지 않은 필드가 있습니다.".to_owned())?;

    let profile_mutex = profile_payment_lock(profile_dir);
    let _guard = profile_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    match req {
        PaymentPolicyRequest::List {} => {
            let store = load_payment_policy(profile_dir)?;
            let cards: Vec<&CardPolicy> = store.cards.values().collect();
            Ok(serde_json::json!({
                "ok": true,
                "maxCards": MAX_CARDS,
                "cards": cards,
                "dailySpent": store.ledger.daily_spent,
                "monthlySpent": store.ledger.monthly_spent,
                "chainHeadHash": store.ledger.chain_head_hash,
                "ledgerCount": store.ledger.entries.len(),
                "maxLedgerEntries": MAX_LEDGER_ENTRIES,
                "ledger": store.ledger.entries,
            }))
        }
        PaymentPolicyRequest::UpsertCard { card } => {
            let mut store = load_payment_policy(profile_dir)?;
            store.upsert_card(card)?;
            save_payment_policy(profile_dir, &store)?;
            let cards: Vec<&CardPolicy> = store.cards.values().collect();
            Ok(serde_json::json!({
                "ok": true,
                "cards": cards,
            }))
        }
        PaymentPolicyRequest::DeleteCard { card_id } => {
            let mut store = load_payment_policy(profile_dir)?;
            let removed = store.delete_card(&card_id)?;
            save_payment_policy(profile_dir, &store)?;
            Ok(serde_json::json!({
                "ok": true,
                "removed": removed,
            }))
        }
        PaymentPolicyRequest::EvaluateCheckout { request } => {
            let store = load_payment_policy(profile_dir)?;
            let decision = evaluate_checkout(&store, &request, now_unix);
            Ok(serde_json::json!({
                "ok": true,
                "result": decision,
            }))
        }
        PaymentPolicyRequest::ConfirmCheckout { request, approved } => {
            let entry = record_checkout_decision_locked(profile_dir, &request, approved, now_unix)?;
            Ok(serde_json::json!({
                "ok": true,
                "entry": entry,
            }))
        }
        PaymentPolicyRequest::VerifyLedger {} => {
            let store = load_payment_policy_raw(profile_dir)?;
            let validation_err = store.validate().err();
            let valid = validation_err.is_none();
            Ok(serde_json::json!({
                "ok": valid,
                "chainValid": valid,
                "error": validation_err,
                "cardCount": store.cards.len(),
                "ledgerEntries": store.ledger.entries.len(),
                "chainHeadHash": store.ledger.chain_head_hash,
            }))
        }
        PaymentPolicyRequest::ResetLedger {} => {
            let mut store = load_payment_policy(profile_dir)?;
            store.reset_ledger()?;
            save_payment_policy(profile_dir, &store)?;
            Ok(serde_json::json!({
                "ok": true,
                "ledgerEntries": store.ledger.entries.len(),
                "checkpointSeq": store.ledger.checkpoint_seq,
                "chainHeadHash": store.ledger.chain_head_hash,
                "dailySpent": store.ledger.daily_spent,
                "monthlySpent": store.ledger.monthly_spent,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn sample_card(id: &str) -> CardPolicy {
        CardPolicy {
            card_id: id.to_owned(),
            label: "Naru Personal Visa".to_owned(),
            last4: "4242".to_owned(),
            brand: CardBrand::Visa,
            exp_month: 12,
            exp_year: 2028,
            currency: "KRW".to_owned(),
            per_tx_limit_minor: 100_000,
            daily_limit_minor: Some(200_000),
            monthly_limit_minor: 500_000,
            allowed_merchants: vec!["https://shop.example.com".to_owned()],
            enabled: true,
        }
    }

    #[test]
    fn unix_secs_to_year_month_handles_epoch_leap_days_and_negative() {
        assert_eq!(unix_secs_to_year_month(0), (1970, 1));
        assert_eq!(unix_secs_to_year_month(-86_400), (1969, 12));
        // 2024-02-29 00:00:00 UTC = 19782 * 86400 = 1_709_164_800
        assert_eq!(unix_secs_to_year_month_day(1_709_164_800), (2024, 2, 29));
        assert_eq!(unix_secs_to_year_month(1_709_164_800), (2024, 2));
        // 2026-11-24 00:00:00 UTC = 20781 * 86400 = 1_795_478_400
        assert_eq!(unix_secs_to_year_month_day(1_795_478_400), (2026, 11, 24));
    }

    #[test]
    fn card_policy_rejects_13_or_more_digits_even_invalid_luhn_and_bad_last4() {
        // Invalid Luhn 13 digits scattered inside label MUST still be rejected!
        let mut c = sample_card("card-1");
        c.label = "Card 1234-5678-9012-9".to_owned();
        assert!(c.validate().is_err());

        let mut c2 = sample_card("card-1");
        c2.label = "a1b2c3d4e5f6g7h8i9j0k1l2m3".to_owned();
        assert!(c2.validate().is_err());

        // 12 digits is under the 13-digit threshold and not Luhn-PAN.
        let mut c_ok = sample_card("card-1");
        c_ok.label = "Ref 123456789012".to_owned();
        assert!(c_ok.validate().is_ok());

        // Bad last4
        for bad_last4 in ["123", "12345", "12ab", ""] {
            let mut bad = sample_card("card-1");
            bad.last4 = bad_last4.to_owned();
            assert!(bad.validate().is_err(), "last4={bad_last4}");
        }

        // BiDi in label rejected
        let mut bidi = sample_card("card-1");
        bidi.label = "Visa\u{202E}4242".to_owned();
        assert!(bidi.validate().is_err());

        // HTTP merchant rejected
        let mut http = sample_card("card-1");
        http.allowed_merchants = vec!["http://shop.example.com".to_owned()];
        assert!(http.validate().is_err());
    }

    #[test]
    fn enforces_single_card_only_policy_and_rejects_pan_cvc_json_fields() {
        let mut store = PaymentPolicyStore::new();
        store.upsert_card(sample_card("primary")).unwrap();

        // Updating same card_id succeeds.
        let mut updated = sample_card("primary");
        updated.label = "Updated Primary".to_owned();
        store.upsert_card(updated).unwrap();
        assert_eq!(store.cards.len(), 1);

        // Adding a second distinct card_id fails closed!
        let err = store.upsert_card(sample_card("secondary")).unwrap_err();
        assert!(err.contains("card_limit_reached"));

        // Unknown fields like `pan` or `cvv` are rejected by #[serde(deny_unknown_fields)].
        let dir = TestDir::new();
        let bad_json = br#"{"action":"upsert_card","card":{"card_id":"c1","label":"Test","last4":"1234","brand":"visa","exp_month":12,"exp_year":2028,"currency":"KRW","per_tx_limit_minor":1000,"monthly_limit_minor":5000,"allowed_merchants":["https://shop.example.com"],"enabled":true,"pan":"4111111111111111"}}"#;
        assert!(handle_request_at(dir.path(), bad_json, 1_795_478_400).is_err());
    }

    #[test]
    fn spending_ledger_fails_closed_at_512_without_eviction_and_checks_overflow() {
        let mut ledger = SpendingLedger::new();
        for i in 0..MAX_LEDGER_ENTRIES {
            let cid = format!("chk_{i}");
            ledger
                .append(
                    &cid,
                    "card-1",
                    "https://shop.example.com",
                    100,
                    "KRW",
                    LedgerOutcome::UserApproved,
                    "ok",
                    1_795_478_400 + i as u64,
                )
                .unwrap();
        }
        assert_eq!(ledger.len(), MAX_LEDGER_ENTRIES);
        assert_eq!(ledger.entries[0].checkout_id, "chk_0");

        // 513th entry MUST fail with "ledger_full" and MUST NOT evict entries[0].
        let err = ledger
            .append(
                "chk_overflow",
                "card-1",
                "https://shop.example.com",
                100,
                "KRW",
                LedgerOutcome::UserApproved,
                "ok",
                1_795_479_999,
            )
            .unwrap_err();
        assert_eq!(err, "ledger_full");
        assert_eq!(ledger.len(), MAX_LEDGER_ENTRIES);
        assert_eq!(ledger.entries[0].checkout_id, "chk_0");
        assert!(ledger.verify_chain().is_ok());

        // Checked arithmetic overflow test
        let mut overflow_ledger = SpendingLedger::new();
        overflow_ledger
            .append(
                "big_1",
                "card-1",
                "https://shop.example.com",
                u64::MAX - 10,
                "KRW",
                LedgerOutcome::UserApproved,
                "ok",
                1_795_478_400,
            )
            .unwrap();
        let err = overflow_ledger
            .append(
                "big_2",
                "card-1",
                "https://shop.example.com",
                100,
                "KRW",
                LedgerOutcome::UserApproved,
                "ok",
                1_795_478_401,
            )
            .unwrap_err();
        assert!(err.contains("오버플로"));
    }

    #[test]
    fn checkout_flow_persists_with_ntfs_dacl_and_detects_tampering() {
        let dir = TestDir::new();
        let now = 1_795_478_400u64; // 2026-11-24 UTC
        let mut store = PaymentPolicyStore::new();
        store.upsert_card(sample_card("primary")).unwrap();
        save_payment_policy(dir.path(), &store).unwrap();

        let req = CheckoutRequest {
            checkout_id: "chk-001".to_owned(),
            card_id: "primary".to_owned(),
            merchant_origin: "https://shop.example.com:443".to_owned(),
            amount_minor: 50_000,
            currency: "KRW".to_owned(),
        };

        let decision = evaluate_checkout(&store, &req, now);
        assert!(matches!(
            decision,
            PaymentPolicyDecision::RequireUserApproval {
                remaining_monthly_minor: 450_000,
                ..
            }
        ));

        let entry = record_checkout_decision(dir.path(), &req, true, now).unwrap();
        assert_eq!(entry.seq, 1);
        assert_eq!(entry.outcome, LedgerOutcome::UserApproved);

        // Replay must fail closed!
        let replay = record_checkout_decision(dir.path(), &req, true, now + 1);
        assert!(replay.is_err());

        // Reload verifies chain cleanly.
        let reloaded = load_payment_policy(dir.path()).unwrap();
        assert!(verify_ledger_chain(&reloaded).is_ok());

        // Tamper amount on disk -> load_payment_policy MUST fail closed, and VerifyLedger reports chainValid: false!
        let path = policy_path(dir.path());
        let raw = fs::read_to_string(&path).unwrap();
        let tampered = raw.replace("50000", "1");
        fs::write(&path, tampered).unwrap();
        assert!(load_payment_policy(dir.path()).is_err());
        let verified = handle_request_at(dir.path(), br#"{"action":"verify_ledger"}"#, now + 2).unwrap();
        assert_eq!(verified["ok"], serde_json::Value::Bool(false));
        assert_eq!(verified["chainValid"], serde_json::Value::Bool(false));

        // Restore valid file -> verify ResetLedger preserves daily/monthly accumulators & clears entries/seen_checkout_ids.
        fs::write(&path, &raw).unwrap();
        let reset = handle_request_at(dir.path(), br#"{"action":"reset_ledger"}"#, now + 3).unwrap();
        assert_eq!(reset["ok"], serde_json::Value::Bool(true));
        assert_eq!(reset["ledgerEntries"], 0);
        assert_eq!(reset["checkpointSeq"], 1);
        let after_reset = load_payment_policy(dir.path()).unwrap();
        assert_eq!(after_reset.ledger.daily_spent_for("primary", "2026-11-24"), 50_000);
        assert_eq!(after_reset.ledger.monthly_spent_for("primary", "2026-11"), 50_000);
        assert!(after_reset.seen_checkout_ids.is_empty());

        // Reject port 0 and >=13 digit card/checkout identifiers.
        assert!(canonicalize_https_origin("https://shop.example.com:0").is_err());
        assert!(validate_identifier("4111111111111111", "card_id").is_err());
    }

    #[test]
    fn payment_policy_enforces_vault_lock_when_enrolled() {
        let _global_lock_guard = crate::shell_core::vault::tests::GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = TestDir::new();
        let now_ts = 1_795_478_400u64;
        let t0 = std::time::Instant::now();
        let pass = crate::shell_core::vault::Secret::from_utf16le_str("StrongPaymentVaultPass!1");
        let _recovery =
            crate::shell_core::vault::enroll_profile_lock(dir.path(), &pass, false, t0).unwrap();

        // Unlocked Vault allows listing.
        assert!(handle_request_at(dir.path(), br#"{"action":"list"}"#, now_ts).is_ok());

        // Locked Vault rejects list, upsert_card, and reset_ledger fail-closed.
        crate::shell_core::vault::lock_profile_now(dir.path());
        assert!(handle_request_at(dir.path(), br#"{"action":"list"}"#, now_ts).is_err());
        assert!(handle_request_at(dir.path(), br#"{"action":"reset_ledger"}"#, now_ts).is_err());
        let upsert_body = serde_json::to_vec(&serde_json::json!({
            "action": "upsert_card",
            "card": sample_card("primary"),
        }))
        .unwrap();
        assert!(handle_request_at(dir.path(), &upsert_body, now_ts).is_err());
    }
}
