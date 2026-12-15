//! Encrypted 1-card payment secret vault (`<profile>/naru/vault.card_secret.enc`).
//!
//! Security invariants:
//! - Strictly 1 card (`MAX_CARDS = 1`), 1:1 bound to `payment.policy.json`'s sole `CardPolicy`.
//! - NEVER accepts, prompts for, or stores CVV/CVC/CVV2/security_code/PIN anywhere.
//! - Zero plaintext PAN JSON input/output: PAN enters ONLY via Win32 native modal
//!   (`native::prompt_card_pan_and_holder` with `ES_PASSWORD` + `WDA_EXCLUDEFROMCAPTURE` +
//!   immediate `write_volatile(0)` wiping) and exits ONLY as an ephemeral UTF-16LE `Secret`
//!   via `checkout_card_field` for host-side TOCTOU-verified autofill.
//! - Reuses `super::identity::sealed_store` for HKDF-SHA256 + AES-256-GCM / DPAPI crypto
//!   and handle-first anti-reparse/single-hardlink/NTFS `PROTECTED_DACL` persistence.

use super::{
    autofill_guard::AutofillFieldKind,
    health::is_bidi_or_format_char,
    identity::sealed_store,
    lock::VaultDek,
    payment_policy::{self, canonicalize_https_origin, contains_possible_pan, CardPolicy},
    wipe, Secret,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fmt, path::Path};

pub const CARD_SECRET_FILE: &str = "vault.card_secret.enc";
pub const CARD_SECRET_MAGIC: &[u8; 9] = b"NARUCARD\x01";
pub const CARD_SECRET_SCHEMA_VERSION: u8 = 1;
pub const CARD_SECRET_HKDF_INFO: &[u8] = b"naru-vault-card-v1";
pub const MAX_CARDS: usize = payment_policy::MAX_CARDS;
pub const MAX_CARD_SECRET_FILE_BYTES: usize = 16 * 1024;
pub const MAX_CARDHOLDER_CHARS: usize = 80;
const MAX_JSON_SCAN_DEPTH: usize = 16;

const FORBIDDEN_CARD_JSON_KEYS: &[&str] = &[
    "pan",
    "card_number",
    "cardnumber",
    "card_pan",
    "number",
    "cvv",
    "cvc",
    "cvv2",
    "cid",
    "security_code",
    "securitycode",
    "pin",
    "track1",
    "track2",
];

/// Decrypted in-memory card secret. Intentionally does NOT derive `Serialize` or `Deserialize`
/// publicly, omits CVV/CVC completely, redacts `Debug`, and volatile-zeroizes on `Drop`.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedCardSecret {
    pub version: u8,
    pub card_id: String,
    pub cardholder_name: String,
    pub pan_digits: String,
    pub exp_month: u8,
    pub exp_year: u16,
}

impl fmt::Debug for SealedCardSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SealedCardSecret([REDACTED])")
    }
}

impl Drop for SealedCardSecret {
    fn drop(&mut self) {
        sealed_store::wipe_string(&mut self.card_id);
        sealed_store::wipe_string(&mut self.cardholder_name);
        sealed_store::wipe_string(&mut self.pan_digits);
    }
}

/// Private wire schema serialized ONLY inside the AES-256-GCM / DPAPI sealed file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCardSecret {
    version: u8,
    card_id: String,
    cardholder_name: String,
    pan_digits: String,
    exp_month: u8,
    exp_year: u16,
}

impl Drop for WireCardSecret {
    fn drop(&mut self) {
        sealed_store::wipe_string(&mut self.card_id);
        sealed_store::wipe_string(&mut self.cardholder_name);
        sealed_store::wipe_string(&mut self.pan_digits);
    }
}

/// Ephemeral native-dialog input buffer wiped with `write_volatile(0)` on `Drop`.
pub struct NativeCardSecretInput {
    pub cardholder_name: String,
    pub pan_raw: String,
}

impl fmt::Debug for NativeCardSecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NativeCardSecretInput([REDACTED])")
    }
}

impl Drop for NativeCardSecretInput {
    fn drop(&mut self) {
        sealed_store::wipe_string(&mut self.cardholder_name);
        sealed_store::wipe_string(&mut self.pan_raw);
    }
}

fn is_valid_luhn_digits(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &b in digits.iter().rev() {
        if !b.is_ascii_digit() {
            return false;
        }
        let mut val = u32::from(b - b'0');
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

struct ZeroizingCardString(String);

impl ZeroizingCardString {
    fn into_secret_string(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

impl Drop for ZeroizingCardString {
    fn drop(&mut self) {
        if !self.0.is_empty() || self.0.capacity() > 0 {
            sealed_store::wipe_string(&mut self.0);
        }
    }
}

fn sanitize_cardholder_name_zeroizing(raw: &str) -> Result<ZeroizingCardString, String> {
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("카드 소유자 이름에 허용되지 않은 제어 문자나 서식 문자가 있습니다.".into());
    }
    let trimmed = raw.trim();
    let char_count = trimmed.chars().count();
    if char_count == 0 || char_count > MAX_CARDHOLDER_CHARS {
        return Err("카드 소유자 이름은 1~80자로 입력해 주세요.".into());
    }
    let digit_count = trimmed.bytes().filter(u8::is_ascii_digit).count();
    if digit_count >= 13 || contains_possible_pan(trimmed) {
        return Err("카드 소유자 이름에 카드 번호(PAN)를 입력할 수 없습니다.".into());
    }
    Ok(ZeroizingCardString(trimmed.to_owned()))
}

fn normalize_and_validate_pan_zeroizing(
    raw_pan: &str,
    expected_last4: &str,
) -> Result<ZeroizingCardString, String> {
    if raw_pan
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("카드 번호에 허용되지 않은 제어 문자나 서식 문자가 있습니다.".into());
    }
    let mut digits = ZeroizingCardString(String::with_capacity(24));
    for ch in raw_pan.chars() {
        if ch.is_ascii_digit() {
            if digits.0.len() >= 19 {
                return Err("카드 번호는 13~19자리 숫자여야 합니다.".into());
            }
            digits.0.push(ch);
        } else if ch == ' ' || ch == '-' {
            continue;
        } else {
            return Err("카드 번호는 숫자와 공백/하이픈만 입력할 수 있습니다.".into());
        }
    }
    if !(13..=19).contains(&digits.0.len()) {
        return Err("카드 번호는 13~19자리 숫자여야 합니다.".into());
    }
    if !is_valid_luhn_digits(digits.0.as_bytes()) {
        return Err("카드 번호(Luhn 검증)가 올바르지 않습니다.".into());
    }
    if !digits.0.ends_with(expected_last4) {
        return Err("입력한 카드 번호의 마지막 4자리가 등록된 카드 정책과 일치하지 않습니다.".into());
    }
    Ok(digits)
}

pub fn validate_sealed_card_secret_against_policy(
    secret: &SealedCardSecret,
    policy: &CardPolicy,
) -> Result<(), String> {
    policy.validate()?;
    if secret.version != CARD_SECRET_SCHEMA_VERSION {
        return Err("지원하지 않는 카드 시크릿 버전입니다.".into());
    }
    if secret.card_id != policy.card_id {
        return Err("카드 시크릿과 결제 정책의 card_id가 일치하지 않습니다.".into());
    }
    if secret.exp_month != policy.exp_month || secret.exp_year != policy.exp_year {
        return Err("카드 시크릿과 결제 정책의 유효기간이 일치하지 않습니다.".into());
    }
    let holder = sanitize_cardholder_name_zeroizing(&secret.cardholder_name)?;
    if holder.0 != secret.cardholder_name {
        return Err("카드 소유자 이름 형식이 올바르지 않습니다.".into());
    }
    drop(holder);
    if secret.pan_digits.len() < 13
        || secret.pan_digits.len() > 19
        || !secret.pan_digits.bytes().all(|b| b.is_ascii_digit())
        || !is_valid_luhn_digits(secret.pan_digits.as_bytes())
        || !secret.pan_digits.ends_with(&policy.last4)
    {
        return Err("저장된 카드 번호 무결성 검증에 실패했습니다.".into());
    }
    Ok(())
}

/// Recursively rejects any forbidden PAN/CVV/CVC/PIN JSON key (case-insensitive).
pub fn reject_forbidden_card_keys(val: &Value) -> Result<(), String> {
    fn walk(v: &Value, depth: usize) -> Result<(), String> {
        if depth > MAX_JSON_SCAN_DEPTH {
            return Err("요청 JSON 중첩 깊이가 허용 한도를 넘었습니다.".into());
        }
        match v {
            Value::Object(map) => {
                for (k, child) in map {
                    let lower = k.to_ascii_lowercase();
                    if FORBIDDEN_CARD_JSON_KEYS.contains(&lower.as_str()) {
                        return Err(format!(
                            "보안상 JSON 요청에 민감 카드 필드({k})를 포함할 수 없습니다."
                        ));
                    }
                    walk(child, depth + 1)?;
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(val, 0)
}

/// Parses `{ "action": "card_secret_enroll_prompt", "card_id": "..." }`,
/// strictly rejecting PAN/CVV/CVC/PIN and any unknown keys.
pub fn parse_card_enroll_prompt_request(body: &[u8]) -> Result<String, String> {
    if body.len() > super::MAX_REQUEST {
        return Err("카드 시크릿 요청 크기가 허용 한도를 넘었습니다.".into());
    }
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| "카드 시크릿 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
    reject_forbidden_card_keys(&val)?;
    let Some(obj) = val.as_object() else {
        return Err("카드 시크릿 요청은 JSON 객체여야 합니다.".into());
    };
    if obj.get("action").and_then(Value::as_str) != Some("card_secret_enroll_prompt") {
        return Err("지원하지 않는 카드 시크릿 액션입니다.".into());
    }
    for key in obj.keys() {
        if !matches!(key.as_str(), "action" | "card_id") {
            return Err("카드 시크릿 등록 요청에 알 수 없는 필드가 포함되어 있습니다.".into());
        }
    }
    let card_id = obj
        .get("card_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= payment_policy::MAX_CARD_ID_BYTES)
        .ok_or_else(|| "card_id가 필요합니다.".to_owned())?;
    if card_id
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("card_id에 허용되지 않은 문자가 있습니다.".into());
    }
    Ok(card_id.to_owned())
}

fn load_sealed_internal(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
) -> Result<Option<SealedCardSecret>, String> {
    let Some(wire) = sealed_store::load_and_open_json::<WireCardSecret>(
        profile_dir,
        CARD_SECRET_FILE,
        CARD_SECRET_MAGIC,
        CARD_SECRET_HKDF_INFO,
        dek,
        MAX_CARD_SECRET_FILE_BYTES,
    )?
    else {
        return Ok(None);
    };
    let secret = SealedCardSecret {
        version: wire.version,
        card_id: wire.card_id.clone(),
        cardholder_name: wire.cardholder_name.clone(),
        pan_digits: wire.pan_digits.clone(),
        exp_month: wire.exp_month,
        exp_year: wire.exp_year,
    };
    drop(wire);
    Ok(Some(secret))
}

fn save_sealed_internal(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    secret: &SealedCardSecret,
) -> Result<(), String> {
    let wire = WireCardSecret {
        version: secret.version,
        card_id: secret.card_id.clone(),
        cardholder_name: secret.cardholder_name.clone(),
        pan_digits: secret.pan_digits.clone(),
        exp_month: secret.exp_month,
        exp_year: secret.exp_year,
    };
    let res = sealed_store::seal_and_save_json(
        profile_dir,
        CARD_SECRET_FILE,
        "vault_card_secret",
        CARD_SECRET_MAGIC,
        CARD_SECRET_HKDF_INFO,
        dek,
        &wire,
        MAX_CARD_SECRET_FILE_BYTES,
    );
    drop(wire);
    res
}

/// Atomically deletes `<profile>/naru/vault.card_secret.enc` after anti-reparse/anti-hardlink checks.
pub fn delete_card_secret(profile_dir: &Path) -> Result<bool, String> {
    sealed_store::delete_sealed_file(profile_dir, CARD_SECRET_FILE)
}

pub(in crate::shell_core::vault) type MigratedSealedBlobs = (Vec<u8>, Vec<u8>);

pub(in crate::shell_core::vault) fn prepare_enroll_dek_migration(
    profile_dir: &Path,
    dek: &VaultDek,
) -> Result<Option<MigratedSealedBlobs>, String> {
    sealed_store::prepare_dek_migration::<WireCardSecret>(
        profile_dir,
        CARD_SECRET_FILE,
        CARD_SECRET_MAGIC,
        CARD_SECRET_HKDF_INFO,
        dek,
        MAX_CARD_SECRET_FILE_BYTES,
    )
}

pub(in crate::shell_core::vault) fn save_raw_migrated_file(
    profile_dir: &Path,
    raw: &[u8],
) -> Result<(), String> {
    sealed_store::save_raw_sealed_bytes(profile_dir, CARD_SECRET_FILE, "vault_card_secret", raw)
}

/// Enrolls or updates the single `SealedCardSecret` using an explicit native prompt callback
/// (`prompt_fn`), re-acquiring the profile DEK after the modal UI finishes so any
/// `WTS_SESSION_LOCK` or `lock_now` aborts sealing cleanly.
pub fn enroll_card_secret_with_prompt_and_reacquire<F>(
    profile_dir: &Path,
    card_id: &str,
    prompt_fn: F,
    reacquire_dek: &dyn Fn() -> Result<Option<VaultDek>, String>,
) -> Result<Value, String>
where
    F: FnOnce(&CardPolicy) -> Result<Option<NativeCardSecretInput>, String>,
{
    let store = payment_policy::load_payment_policy(profile_dir)?;
    if store.cards.len() > MAX_CARDS {
        return Err("1카드 전용 정책 위반: 카드는 최대 1개만 등록할 수 있습니다.".into());
    }
    let policy = store
        .cards
        .get(card_id)
        .ok_or_else(|| "먼저 결제 정책에서 해당 카드를 등록해 주세요.".to_owned())?;
    policy.validate()?;

    let initial_dek = reacquire_dek()?;
    if let Some(existing) = load_sealed_internal(profile_dir, initial_dek.as_ref())? {
        let same_card = existing.card_id == policy.card_id;
        drop(existing);
        if !same_card {
            drop(initial_dek);
            return Err("card_limit_reached: 이미 다른 카드의 시크릿이 등록되어 있습니다.".into());
        }
    }
    drop(initial_dek);

    let input_opt = prompt_fn(policy)?;
    let fresh_dek = reacquire_dek()?;
    let Some(input) = input_opt else {
        let has_existing = load_sealed_internal(profile_dir, fresh_dek.as_ref())?.is_some();
        drop(fresh_dek);
        return Ok(json!({
            "ok": true,
            "cancelled": true,
            "hasCardSecret": has_existing,
            "cardId": policy.card_id,
            "last4": policy.last4,
        }));
    };

    // Re-load `payment.policy.json` AFTER native prompt and DEK reacquisition to defeat
    // concurrent `/v1/payment-policy` modification/deletion TOCTOU races.
    let fresh_store_res = payment_policy::load_payment_policy(profile_dir);
    let fresh_store = match fresh_store_res {
        Ok(s) => s,
        Err(e) => {
            drop(input);
            drop(fresh_dek);
            return Err(e);
        }
    };
    if fresh_store.cards.len() > MAX_CARDS {
        drop(input);
        drop(fresh_dek);
        return Err("1카드 전용 정책 위반: 카드는 최대 1개만 등록할 수 있습니다.".into());
    }
    let Some(fresh_policy) = fresh_store.cards.get(card_id) else {
        drop(input);
        drop(fresh_dek);
        return Err("카드 입력 중 결제 정책 카드가 삭제되었습니다.".into());
    };
    if let Err(e) = fresh_policy.validate() {
        drop(input);
        drop(fresh_dek);
        return Err(e);
    }

    let holder = sanitize_cardholder_name_zeroizing(&input.cardholder_name);
    let pan_digits = holder
        .as_ref()
        .ok()
        .map(|_| normalize_and_validate_pan_zeroizing(&input.pan_raw, &fresh_policy.last4));
    drop(input);

    let holder_ok = match holder {
        Ok(h) => h,
        Err(e) => {
            drop(fresh_dek);
            return Err(e);
        }
    };
    let pan_ok = match pan_digits {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            drop(holder_ok);
            drop(fresh_dek);
            return Err(e);
        }
        None => {
            drop(holder_ok);
            drop(fresh_dek);
            return Err("카드 소유자 이름 검증에 실패했습니다.".into());
        }
    };

    let secret = SealedCardSecret {
        version: CARD_SECRET_SCHEMA_VERSION,
        card_id: fresh_policy.card_id.clone(),
        cardholder_name: holder_ok.into_secret_string(),
        pan_digits: pan_ok.into_secret_string(),
        exp_month: fresh_policy.exp_month,
        exp_year: fresh_policy.exp_year,
    };
    validate_sealed_card_secret_against_policy(&secret, fresh_policy)?;
    save_sealed_internal(profile_dir, fresh_dek.as_ref(), &secret)?;
    drop(fresh_dek);
    drop(secret);

    Ok(json!({
        "ok": true,
        "cancelled": false,
        "hasCardSecret": true,
        "cardId": fresh_policy.card_id,
        "last4": fresh_policy.last4,
    }))
}

/// Enrolls or updates the single `SealedCardSecret` using an explicit native prompt callback
/// (`prompt_fn`), verifying `CardPolicy` existence, `MAX_CARDS == 1`, Luhn, and `last4`.
/// Returns ONLY non-secret metadata (`hasCardSecret`, `cardId`, `last4`).
pub fn enroll_card_secret_with_prompt<F>(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    card_id: &str,
    prompt_fn: F,
) -> Result<Value, String>
where
    F: FnOnce(&CardPolicy) -> Result<Option<NativeCardSecretInput>, String>,
{
    enroll_card_secret_with_prompt_and_reacquire(profile_dir, card_id, prompt_fn, &|| {
        Ok(dek.map(VaultDek::clone_zeroizing))
    })
}

pub fn enroll_card_secret_native(
    profile_dir: &Path,
    owner_hwnd: isize,
    dek: Option<&VaultDek>,
    card_id: &str,
) -> Result<Value, String> {
    enroll_card_secret_native_with_reacquire(profile_dir, owner_hwnd, card_id, &|| {
        Ok(dek.map(VaultDek::clone_zeroizing))
    })
}

pub fn enroll_card_secret_native_with_reacquire(
    profile_dir: &Path,
    owner_hwnd: isize,
    card_id: &str,
    reacquire_dek: &dyn Fn() -> Result<Option<VaultDek>, String>,
) -> Result<Value, String> {
    enroll_card_secret_with_prompt_and_reacquire(
        profile_dir,
        card_id,
        |policy| native::prompt_card_pan_and_holder(owner_hwnd, policy),
        reacquire_dek,
    )
}

pub fn load_card_secret_status(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
) -> Result<Value, String> {
    let store = payment_policy::load_payment_policy(profile_dir)?;
    let policy = store.cards.values().next();
    let secret = load_sealed_internal(profile_dir, dek)?;
    match (policy, secret) {
        (Some(pol), Some(sec)) => {
            let valid = validate_sealed_card_secret_against_policy(&sec, pol).is_ok();
            drop(sec);
            Ok(json!({
                "ok": true,
                "hasCardSecret": valid,
                "cardId": if valid { Some(&pol.card_id) } else { None },
                "last4": if valid { Some(&pol.last4) } else { None },
            }))
        }
        (pol, sec) => {
            let has_orphaned = sec.is_some();
            drop(sec);
            Ok(json!({
                "ok": true,
                "hasCardSecret": false,
                "orphaned": has_orphaned,
                "cardId": pol.map(|p| p.card_id.as_str()),
                "last4": pol.map(|p| p.last4.as_str()),
            }))
        }
    }
}

/// Checks out ONLY the requested card autofill field as UTF-16LE inside a zeroizing [`Secret`],
/// verifying strict `https://`, `CardPolicy` (`enabled`, unexpired, `allowed_merchants`), and
/// `SealedCardSecret` consistency before releasing the single field.
pub fn checkout_card_field(
    profile_dir: &Path,
    card_id: &str,
    expected_origin: &str,
    field_type: AutofillFieldKind,
    dek: Option<&VaultDek>,
    now_unix: u64,
) -> Result<Secret, String> {
    if !field_type.is_card() {
        return Err("결제 카드 자동완성 필드 형식이 아닙니다.".into());
    }
    let canonical_origin = canonicalize_https_origin(expected_origin)?;
    let store = payment_policy::load_payment_policy(profile_dir)?;
    if store.cards.len() > MAX_CARDS {
        return Err("1카드 전용 정책 위반 상태입니다.".into());
    }
    let policy = store
        .cards
        .get(card_id)
        .ok_or_else(|| "등록된 결제 카드 정책을 찾을 수 없습니다.".to_owned())?;
    policy.validate()?;
    if !policy.enabled {
        return Err("비활성화된 결제 카드입니다.".into());
    }
    let now_i64 = i64::try_from(now_unix).map_err(|_| "현재 시각 값이 올바르지 않습니다.".to_owned())?;
    let (now_year, now_month) = payment_policy::unix_secs_to_year_month(now_i64);
    if (i32::from(policy.exp_year), policy.exp_month) < (now_year, now_month) {
        return Err("유효기간이 만료된 결제 카드입니다.".into());
    }
    if !policy
        .allowed_merchants
        .iter()
        .any(|m| m == &canonical_origin)
    {
        return Err("허용 가맹점 목록에 없는 HTTPS 오리진입니다.".into());
    }

    let secret = load_sealed_internal(profile_dir, dek)?
        .ok_or_else(|| "저장된 암호화 카드 시크릿이 없습니다.".to_owned())?;
    if let Err(err) = validate_sealed_card_secret_against_policy(&secret, policy) {
        drop(secret);
        return Err(err);
    }

    let result = match field_type {
        AutofillFieldKind::CardNumber => sealed_store::encode_utf16le_secret(&secret.pan_digits),
        AutofillFieldKind::CardHolder => {
            sealed_store::encode_utf16le_secret(&secret.cardholder_name)
        }
        AutofillFieldKind::CardExpiryMonth => {
            let mut s = format!("{:02}", secret.exp_month);
            let res = sealed_store::encode_utf16le_secret(&s);
            sealed_store::wipe_string(&mut s);
            res
        }
        AutofillFieldKind::CardExpiryYear => {
            let mut s = format!("{:04}", secret.exp_year);
            let res = sealed_store::encode_utf16le_secret(&s);
            sealed_store::wipe_string(&mut s);
            res
        }
        AutofillFieldKind::CardExpiryMmYy => {
            let mut s = format!("{:02}/{:02}", secret.exp_month, secret.exp_year % 100);
            let res = sealed_store::encode_utf16le_secret(&s);
            sealed_store::wipe_string(&mut s);
            res
        }
        _ => Err("결제 카드 자동완성 필드 형식이 아닙니다.".into()),
    };
    drop(secret);
    result
}

/// JSON request dispatcher for `/v1/vault` card secret actions (`card_secret_status`,
/// `card_secret_enroll_prompt`, `card_secret_delete`) using `reacquire_dek` so any
/// lock event during native modal entry aborts sealing cleanly. Rejects PAN/CVV/CVC in JSON.
pub fn handle_request_with_reacquire(
    profile_dir: &Path,
    owner_hwnd: isize,
    reacquire_dek: &dyn Fn() -> Result<Option<VaultDek>, String>,
    body: &[u8],
) -> Result<Value, String> {
    if body.len() > super::MAX_REQUEST {
        return Err("카드 시크릿 요청 크기가 허용 한도를 넘었습니다.".into());
    }
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| "카드 시크릿 요청 JSON 형식이 올바르지 않습니다.".to_owned())?;
    reject_forbidden_card_keys(&val)?;
    let Some(obj) = val.as_object() else {
        return Err("카드 시크릿 요청은 JSON 객체여야 합니다.".into());
    };
    match obj.get("action").and_then(Value::as_str) {
        Some("card_secret_enroll_prompt") => {
            let card_id = parse_card_enroll_prompt_request(body)?;
            enroll_card_secret_native_with_reacquire(profile_dir, owner_hwnd, &card_id, reacquire_dek)
        }
        Some("card_secret_delete") => {
            for key in obj.keys() {
                if !matches!(key.as_str(), "action" | "card_id") {
                    return Err("카드 시크릿 삭제 요청에 알 수 없는 필드가 있습니다.".into());
                }
            }
            let dek = reacquire_dek()?;
            if let Some(raw_cid) = obj.get("card_id") {
                let cid = raw_cid
                    .as_str()
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= payment_policy::MAX_CARD_ID_BYTES
                            && !s.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
                    })
                    .ok_or_else(|| "삭제 요청의 card_id 형식이 올바르지 않습니다.".to_owned())?;
                if let Some(sealed) = load_sealed_internal(profile_dir, dek.as_ref())? {
                    let matches_id = sealed.card_id == cid;
                    drop(sealed);
                    if !matches_id {
                        return Err("요청한 card_id가 저장된 카드 시크릿과 일치하지 않습니다.".into());
                    }
                } else {
                    let store = payment_policy::load_payment_policy(profile_dir)?;
                    if let Some(pol) = store.cards.values().next() {
                        if pol.card_id != cid {
                            return Err("요청한 card_id가 등록된 결제 카드와 일치하지 않습니다.".into());
                        }
                    }
                }
            }
            let deleted = delete_card_secret(profile_dir)?;
            Ok(json!({ "ok": true, "deleted": deleted }))
        }
        Some("card_secret_status") => {
            for key in obj.keys() {
                if key != "action" {
                    return Err("카드 시크릿 상태 요청에 알 수 없는 필드가 있습니다.".into());
                }
            }
            let dek = reacquire_dek()?;
            load_card_secret_status(profile_dir, dek.as_ref())
        }
        _ => Err("지원하지 않는 카드 시크릿 액션입니다.".into()),
    }
}

/// JSON request dispatcher for `/v1/vault` card secret actions (`card_secret_status`,
/// `card_secret_enroll_prompt`, `card_secret_delete`). Rejects PAN/CVV/CVC in JSON.
pub fn handle_request(
    profile_dir: &Path,
    owner_hwnd: isize,
    dek: Option<&VaultDek>,
    body: &[u8],
) -> Result<Value, String> {
    handle_request_with_reacquire(
        profile_dir,
        owner_hwnd,
        &|| Ok(dek.map(VaultDek::clone_zeroizing)),
        body,
    )
}

#[cfg(not(windows))]
mod native {
    use super::*;

    pub(super) fn prompt_card_pan_and_holder(
        _owner_hwnd: isize,
        _policy: &CardPolicy,
    ) -> Result<Option<NativeCardSecretInput>, String> {
        Err("카드 번호 네이티브 입력 창은 Windows에서만 지원됩니다.".into())
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::ffi::c_void;
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
            UI::WindowsAndMessaging::{
                DialogBoxIndirectParamW, EndDialog, GetDlgItemTextW, GetWindowLongPtrW,
                GetWindowThreadProcessId, IsWindow, SendDlgItemMessageW, SetDlgItemTextW,
                SetWindowLongPtrW, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT,
                ES_AUTOHSCROLL, ES_PASSWORD, GWLP_HINSTANCE, IDCANCEL, IDOK, WINDOW_LONG_PTR_INDEX,
                WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
                WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
            },
        },
    };

    const DWLP_USER: WINDOW_LONG_PTR_INDEX =
        WINDOW_LONG_PTR_INDEX(2 * std::mem::size_of::<isize>() as i32);
    const HEADER_ID: i32 = 200;
    const HOLDER_LABEL_ID: i32 = 201;
    const HOLDER_EDIT_ID: i32 = 202;
    const PAN_LABEL_ID: i32 = 203;
    const PAN_EDIT_ID: i32 = 204;
    const ERROR_ID: i32 = 205;
    const EM_SETLIMITTEXT: u32 = 0x00c5;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const MAX_HOLDER_UNITS: usize = 80;
    const MAX_PAN_UNITS: usize = 32;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowDisplayAffinity(hwnd: *mut c_void, affinity: u32) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().filter(|&u| u != 0).chain(Some(0)).collect()
    }

    fn owner(raw: isize) -> Result<HWND, String> {
        let hwnd = HWND(raw as *mut c_void);
        let mut process = 0;
        if unsafe { IsWindow(Some(hwnd)).as_bool() }
            && unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) } != 0
            && process == std::process::id()
        {
            return Ok(hwnd);
        }
        Err("카드 입력 창을 열 나루 윈도우를 찾을 수 없습니다.".into())
    }

    struct CardDialogState {
        header: Vec<u16>,
        holder: [u16; MAX_HOLDER_UNITS + 1],
        holder_used: usize,
        pan: [u16; MAX_PAN_UNITS + 1],
        pan_used: usize,
        affinity_failed: bool,
    }

    impl Drop for CardDialogState {
        fn drop(&mut self) {
            wipe(&mut self.holder);
            wipe(&mut self.pan);
        }
    }

    fn clear_dialog_edits(hwnd: HWND) {
        let empty = [0u16];
        unsafe {
            let _ = SetDlgItemTextW(hwnd, HOLDER_EDIT_ID, PCWSTR(empty.as_ptr()));
            let _ = SetDlgItemTextW(hwnd, PAN_EDIT_ID, PCWSTR(empty.as_ptr()));
        }
    }

    unsafe extern "system" fn card_dialog_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        match message {
            WM_INITDIALOG => {
                let state = unsafe { (lparam.0 as *mut CardDialogState).as_mut() };
                let Some(state) = state else { return 0 };
                unsafe {
                    SetWindowLongPtrW(hwnd, DWLP_USER, lparam.0);
                    if SetWindowDisplayAffinity(hwnd.0, WDA_EXCLUDEFROMCAPTURE) == 0 {
                        state.affinity_failed = true;
                        clear_dialog_edits(hwnd);
                        let _ = EndDialog(hwnd, 0);
                        return 0;
                    }
                    let _ = SetDlgItemTextW(hwnd, HEADER_ID, PCWSTR(state.header.as_ptr()));
                    SendDlgItemMessageW(
                        hwnd,
                        HOLDER_EDIT_ID,
                        EM_SETLIMITTEXT,
                        WPARAM(MAX_HOLDER_UNITS),
                        LPARAM(0),
                    );
                    SendDlgItemMessageW(
                        hwnd,
                        PAN_EDIT_ID,
                        EM_SETLIMITTEXT,
                        WPARAM(MAX_PAN_UNITS),
                        LPARAM(0),
                    );
                }
                1
            }
            WM_COMMAND if wparam.0 as u16 == IDOK.0 as u16 => {
                let state =
                    unsafe { (GetWindowLongPtrW(hwnd, DWLP_USER) as *mut CardDialogState).as_mut() };
                let Some(state) = state else { return 0 };
                state.holder_used =
                    unsafe { GetDlgItemTextW(hwnd, HOLDER_EDIT_ID, &mut state.holder) } as usize;
                state.pan_used =
                    unsafe { GetDlgItemTextW(hwnd, PAN_EDIT_ID, &mut state.pan) } as usize;
                if state.holder_used == 0 || state.pan_used == 0 {
                    wipe(&mut state.holder);
                    wipe(&mut state.pan);
                    state.holder_used = 0;
                    state.pan_used = 0;
                    let err = wide("카드 소유자 이름과 카드 번호를 모두 입력해 주세요.");
                    let _ = unsafe { SetDlgItemTextW(hwnd, ERROR_ID, PCWSTR(err.as_ptr())) };
                    return 1;
                }
                clear_dialog_edits(hwnd);
                let _ = unsafe { EndDialog(hwnd, 1) };
                1
            }
            WM_CLOSE => {
                clear_dialog_edits(hwnd);
                let _ = unsafe { EndDialog(hwnd, 0) };
                1
            }
            WM_COMMAND if wparam.0 as u16 == IDCANCEL.0 as u16 => {
                clear_dialog_edits(hwnd);
                let _ = unsafe { EndDialog(hwnd, 0) };
                1
            }
            _ => 0,
        }
    }

    fn push_u32(words: &mut Vec<u16>, value: u32) {
        words.extend([value as u16, (value >> 16) as u16]);
    }

    fn card_template() -> Vec<u32> {
        let mut words = Vec::new();
        push_u32(
            &mut words,
            WS_POPUP.0
                | WS_CAPTION.0
                | WS_SYSMENU.0
                | DS_MODALFRAME as u32
                | DS_CENTER as u32
                | DS_SETFONT as u32,
        );
        push_u32(&mut words, 0);
        // 8 controls: header, holder label, holder edit, pan label, pan edit (ES_PASSWORD), error, OK, Cancel.
        // Intentionally NO CVV/CVC control.
        words.extend([8, 0, 0, 280, 142, 0, 0]);
        words.extend(wide("나루 Vault 결제 카드 번호 등록"));
        words.push(9);
        words.extend(wide("Segoe UI"));

        let controls = [
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 8, 256, 26],
                HEADER_ID,
                0x82u16,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 38, 256, 10],
                HOLDER_LABEL_ID,
                0x82u16,
                "카드 소유자 이름 (Cardholder Name)",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
                [12, 49, 256, 15],
                HOLDER_EDIT_ID,
                0x81u16,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 70, 256, 10],
                PAN_LABEL_ID,
                0x82u16,
                "카드 번호 (PAN, 숫자 13~19자리 · CVV는 저장하지 않음)",
            ),
            (
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_TABSTOP.0
                    | WS_BORDER.0
                    | ES_PASSWORD as u32
                    | ES_AUTOHSCROLL as u32,
                [12, 81, 256, 15],
                PAN_EDIT_ID,
                0x81u16,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 100, 256, 11],
                ERROR_ID,
                0x82u16,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 1,
                [160, 118, 50, 16],
                IDOK.0,
                0x80u16,
                "저장",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
                [218, 118, 50, 16],
                IDCANCEL.0,
                0x80u16,
                "취소",
            ),
        ];

        for (style, rect, id, class, caption) in controls {
            if !words.len().is_multiple_of(2) {
                words.push(0);
            }
            push_u32(&mut words, style);
            push_u32(&mut words, 0);
            words.extend(rect);
            words.extend([id as u16, 0xffff, class]);
            words.extend(wide(caption));
            words.push(0);
        }

        words
            .chunks(2)
            .map(|word| u32::from(word[0]) | (u32::from(*word.get(1).unwrap_or(&0)) << 16))
            .collect()
    }

    pub(super) fn prompt_card_pan_and_holder(
        owner_hwnd: isize,
        policy: &CardPolicy,
    ) -> Result<Option<NativeCardSecretInput>, String> {
        let owner = owner(owner_hwnd)?;
        let clean_label: String = policy
            .label
            .chars()
            .filter(|&ch| !ch.is_control() && !is_bidi_or_format_char(ch))
            .take(64)
            .collect();
        let header_text = format!(
            "{clean_label} (****-{})\n카드 소유자와 카드 번호(PAN)만 안전하게 암호화 저장합니다.",
            policy.last4
        );
        let template = card_template();
        let mut state = CardDialogState {
            header: wide(&header_text),
            holder: [0; MAX_HOLDER_UNITS + 1],
            holder_used: 0,
            pan: [0; MAX_PAN_UNITS + 1],
            pan_used: 0,
            affinity_failed: false,
        };
        let result = unsafe {
            let instance = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as *mut c_void);
            DialogBoxIndirectParamW(
                Some(instance),
                template.as_ptr().cast::<DLGTEMPLATE>(),
                Some(owner),
                Some(card_dialog_proc),
                LPARAM((&mut state as *mut CardDialogState) as isize),
            )
        };
        let out = if state.affinity_failed {
            Err("캡처 방지 보안 창 설정(WDA_EXCLUDEFROMCAPTURE)에 실패해 카드 입력을 중단했습니다.".into())
        } else {
            match result {
                0 => Ok(None),
                1 => {
                    let holder = ZeroizingCardString(
                        String::from_utf16(&state.holder[..state.holder_used])
                            .map_err(|_| "카드 소유자 이름 UTF-16 변환에 실패했습니다.".to_owned())?,
                    );
                    let pan = ZeroizingCardString(
                        String::from_utf16(&state.pan[..state.pan_used])
                            .map_err(|_| "카드 번호 UTF-16 변환에 실패했습니다.".to_owned())?,
                    );
                    Ok(Some(NativeCardSecretInput {
                        cardholder_name: holder.into_secret_string(),
                        pan_raw: pan.into_secret_string(),
                    }))
                }
                _ => Err("Windows 카드 시크릿 입력 창을 열지 못했습니다.".into()),
            }
        };
        drop(state);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::fs;

    fn test_dek(byte: u8) -> VaultDek {
        VaultDek::from_secret(Secret(vec![byte; 32])).unwrap()
    }

    fn setup_policy(dir: &Path, card_id: &str, last4: &str, enabled: bool) -> CardPolicy {
        let mut store = payment_policy::PaymentPolicyStore::new();
        let card = CardPolicy {
            card_id: card_id.to_owned(),
            label: "Naru Test Visa".to_owned(),
            last4: last4.to_owned(),
            brand: payment_policy::CardBrand::Visa,
            exp_month: 12,
            exp_year: 2029,
            currency: "KRW".to_owned(),
            per_tx_limit_minor: 100_000,
            daily_limit_minor: Some(200_000),
            monthly_limit_minor: 500_000,
            allowed_merchants: vec!["https://shop.example.com".to_owned()],
            enabled,
        };
        store.upsert_card(card.clone()).unwrap();
        payment_policy::save_payment_policy(dir, &store).unwrap();
        card
    }

    #[test]
    fn card_vault_rejects_cvv_cvc_pan_json_invalid_luhn_last4_mismatch_and_second_card() {
        // 1. Reject PAN/CVV/CVC/PIN in JSON request payloads
        for key in ["pan", "card_number", "cvv", "cvc", "cvv2", "security_code", "pin"] {
            let body = serde_json::to_vec(&json!({
                "action": "card_secret_enroll_prompt",
                "card_id": "card-1",
                key: "123",
            }))
            .unwrap();
            assert!(
                parse_card_enroll_prompt_request(&body).is_err(),
                "forbidden key {key} must be rejected"
            );
        }

        // 2. WireCardSecret rejects unknown fields such as cvv/cvc via deny_unknown_fields
        for forbidden_wire in [
            r#"{"version":1,"card_id":"card-1","cardholder_name":"Alice","pan_digits":"4111111111111111","exp_month":12,"exp_year":2029,"cvv":"123"}"#,
            r#"{"version":1,"card_id":"card-1","cardholder_name":"Alice","pan_digits":"4111111111111111","exp_month":12,"exp_year":2029,"cvc":"456"}"#,
        ] {
            assert!(serde_json::from_str::<WireCardSecret>(forbidden_wire).is_err());
        }

        let dir = TestDir::new();
        let dek = test_dek(0x77);
        setup_policy(dir.path(), "card-1", "1111", true);

        // 3. Invalid Luhn PAN rejected
        let bad_luhn = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Alice Kim".into(),
                pan_raw: "4111 1111 1111 1112".into(),
            }))
        });
        assert!(bad_luhn.is_err());

        // 4. Mismatched last4 rejected
        let bad_last4 = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Alice Kim".into(),
                pan_raw: "4242-4242-4242-4242".into(),
            }))
        });
        assert!(bad_last4.is_err());

        // 5. Too short / too long PAN rejected
        let short_pan = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Alice Kim".into(),
                pan_raw: "411111111111".into(),
            }))
        });
        assert!(short_pan.is_err());

        // 6. Valid PAN with spaces/hyphens succeeds and returns ZERO plaintext PAN
        let ok_res = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Alice Kim".into(),
                pan_raw: "4111-1111 1111-1111".into(),
            }))
        })
        .unwrap();
        assert_eq!(ok_res["ok"], true);
        assert_eq!(ok_res["hasCardSecret"], true);
        assert_eq!(ok_res["last4"], "1111");
        assert!(!ok_res.to_string().contains("411111111111"));
        assert!(!ok_res.to_string().contains("Alice Kim"));

        // 7. Second card registration fails closed (MAX_CARDS = 1)
        let second_err =
            enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-2", |_| {
                panic!("must fail before opening prompt")
            });
        assert!(second_err.is_err());

        // Even if policy file is replaced with card-2 while vault.card_secret.enc still holds card-1,
        // card_vault enforces MAX_CARDS = 1 until delete_card_secret runs!
        setup_policy(dir.path(), "card-2", "4242", true);
        let second_secret_err =
            enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-2", |_| {
                panic!("must reject second card secret while first exists")
            });
        assert!(second_secret_err.is_err());
    }

    #[test]
    fn card_vault_aead_tamper_checkout_origin_policy_and_delete_cleanup() {
        let dir = TestDir::new();
        let dek = test_dek(0x2B);
        let wrong_dek = test_dek(0xB2);
        setup_policy(dir.path(), "card-1", "1111", true);

        enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Alice Kim".into(),
                pan_raw: "4111 1111 1111 1111".into(),
            }))
        })
        .unwrap();

        let enc_path = dir.path().join("naru").join(CARD_SECRET_FILE);
        let raw = fs::read(&enc_path).unwrap();
        assert!(raw.starts_with(CARD_SECRET_MAGIC));
        assert!(!raw.windows(16).any(|w| w == b"4111111111111111"));
        assert!(!raw.windows(9).any(|w| w == b"Alice Kim"));

        // Debug redacts PAN & cardholder
        let loaded = load_sealed_internal(dir.path(), Some(&dek)).unwrap().unwrap();
        let dbg_str = format!("{loaded:?}");
        assert_eq!(dbg_str, "SealedCardSecret([REDACTED])");
        drop(loaded);

        // Wrong DEK & locked vault fail closed
        assert!(load_card_secret_status(dir.path(), Some(&wrong_dek)).is_err());
        assert!(load_card_secret_status(dir.path(), None).is_err());

        // Tamper AAD/tag -> fail closed
        let mut tampered_aad = raw.clone();
        tampered_aad[12] ^= 0x55;
        fs::write(&enc_path, &tampered_aad).unwrap();
        assert!(load_card_secret_status(dir.path(), Some(&dek)).is_err());
        fs::write(&enc_path, &raw).unwrap();

        let decode_utf16le = |sec: Secret| -> String {
            let units: Vec<u16> = sec
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            String::from_utf16(&units).unwrap()
        };

        let now_ok = 1_795_478_400u64; // 2026-11-24 (< 2029-12)
        assert_eq!(
            decode_utf16le(
                checkout_card_field(
                    dir.path(),
                    "card-1",
                    "https://shop.example.com:443",
                    AutofillFieldKind::CardNumber,
                    Some(&dek),
                    now_ok,
                )
                .unwrap()
            ),
            "4111111111111111"
        );
        assert_eq!(
            decode_utf16le(
                checkout_card_field(
                    dir.path(),
                    "card-1",
                    "https://shop.example.com",
                    AutofillFieldKind::CardHolder,
                    Some(&dek),
                    now_ok,
                )
                .unwrap()
            ),
            "Alice Kim"
        );
        assert_eq!(
            decode_utf16le(
                checkout_card_field(
                    dir.path(),
                    "card-1",
                    "https://shop.example.com",
                    AutofillFieldKind::CardExpiryMonth,
                    Some(&dek),
                    now_ok,
                )
                .unwrap()
            ),
            "12"
        );
        assert_eq!(
            decode_utf16le(
                checkout_card_field(
                    dir.path(),
                    "card-1",
                    "https://shop.example.com",
                    AutofillFieldKind::CardExpiryYear,
                    Some(&dek),
                    now_ok,
                )
                .unwrap()
            ),
            "2029"
        );
        assert_eq!(
            decode_utf16le(
                checkout_card_field(
                    dir.path(),
                    "card-1",
                    "https://shop.example.com",
                    AutofillFieldKind::CardExpiryMmYy,
                    Some(&dek),
                    now_ok,
                )
                .unwrap()
            ),
            "12/29"
        );

        // Non-HTTPS (even http://localhost), unallowed merchant, expired, disabled -> ALL rejected
        assert!(checkout_card_field(
            dir.path(),
            "card-1",
            "http://localhost:8080",
            AutofillFieldKind::CardNumber,
            Some(&dek),
            now_ok,
        )
        .is_err());
        assert!(checkout_card_field(
            dir.path(),
            "card-1",
            "https://evil.example.com",
            AutofillFieldKind::CardNumber,
            Some(&dek),
            now_ok,
        )
        .is_err());
        // Expired date (2030-01)
        assert!(checkout_card_field(
            dir.path(),
            "card-1",
            "https://shop.example.com",
            AutofillFieldKind::CardNumber,
            Some(&dek),
            1_893_456_000, // 2030-01-01
        )
        .is_err());

        // Disabled card rejected
        setup_policy(dir.path(), "card-1", "1111", false);
        assert!(checkout_card_field(
            dir.path(),
            "card-1",
            "https://shop.example.com",
            AutofillFieldKind::CardNumber,
            Some(&dek),
            now_ok,
        )
        .is_err());

        // Delete cleanup
        assert!(delete_card_secret(dir.path()).unwrap());
        assert!(!enc_path.exists());
        assert!(!delete_card_secret(dir.path()).unwrap());
    }

    #[test]
    fn card_vault_rejects_post_modal_policy_toctou_and_pan_in_cardholder() {
        let dir = TestDir::new();
        let dek = test_dek(0x3C);
        setup_policy(dir.path(), "card-1", "1111", true);

        // Concurrent policy removal during native prompt must fail closed post-modal.
        let toctou_err = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            setup_policy(dir.path(), "card-2", "2222", true);
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "Bob Lee".into(),
                pan_raw: "4111 1111 1111 1111".into(),
            }))
        })
        .unwrap_err();
        assert!(toctou_err.contains("삭제되었습니다"));
        assert!(!dir.path().join("naru").join(CARD_SECRET_FILE).exists());

        // Restore policy and confirm invalid cardholder (containing PAN) fails closed even with valid PAN.
        setup_policy(dir.path(), "card-1", "1111", true);
        let holder_err = enroll_card_secret_with_prompt(dir.path(), Some(&dek), "card-1", |_| {
            Ok(Some(NativeCardSecretInput {
                cardholder_name: "4111111111111111".into(),
                pan_raw: "4111 1111 1111 1111".into(),
            }))
        })
        .unwrap_err();
        assert!(holder_err.contains("PAN"));
        assert!(load_sealed_internal(dir.path(), Some(&dek)).unwrap().is_none());
    }
}
