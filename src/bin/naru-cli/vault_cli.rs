//! Read-only, zero-plaintext Vault status and health inspection for `naru-cli`.
//!
//! NEVER decrypts `vault.dpapi` entries or DEK plaintext, NEVER exposes salt/nonce/ciphertext,
//! NEVER mutates disk state, and enforces anti-reparse + single-link (`nNumberOfLinks == 1`)
//! handle checks on every inspected profile file.

use naru_browser::shell_core::{
    vault::{
        self,
        health::{self as vault_health, ORIGINS_FILE},
        inspect_backup_header,
        payment_policy::{self, PaymentPolicyStore, MAX_POLICY_FILE_BYTES, PAYMENT_POLICY_FILE},
    },
    DATA_DIR_NAME,
};
use serde::Serialize;
#[cfg(test)]
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::{profile_file, verify_single_link_regular_file, BAD_ARGS, OUTPUT_ERROR};

const VAULT_FILE: &str = "vault.dpapi";
const VAULT_LOCK_FILE: &str = "vault.lock.dpapi";
const MAX_DPAPI_METADATA_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    Status,
    Health,
    InspectBackup(PathBuf),
}

fn validate_backup_path(raw: &str) -> Result<PathBuf, &'static str> {
    if raw.is_empty()
        || raw.chars().any(|ch| {
            ch == '\0'
                || ch.is_control()
                || matches!(ch.general_category(), GeneralCategory::Format)
                || vault_health::is_bidi_or_format_char(ch)
        })
    {
        return Err(BAD_ARGS);
    }
    Ok(PathBuf::from(raw))
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["status"] => Ok(Command::Status),
        ["health"] => Ok(Command::Health),
        ["inspect-backup", raw] if !raw.starts_with('-') => {
            Ok(Command::InspectBackup(validate_backup_path(raw)?))
        }
        ["inspect-backup", "--", raw] => Ok(Command::InspectBackup(validate_backup_path(raw)?)),
        _ => Err(BAD_ARGS),
    }
}

#[derive(Debug, Serialize)]
struct LockMetadataDto {
    state: String,
    enrolled: bool,
    envelope_valid: bool,
    has_master_password: bool,
    has_windows_hello: bool,
    has_recovery_key: bool,
    remaining_idle_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_timeout_secs: Option<u64>,
    backoff_remaining_secs: u64,
    failed_attempts: u32,
}

#[derive(Debug, Serialize)]
struct PaymentSummaryDto {
    present: bool,
    card_registered: bool,
    card_label: Option<String>,
    last4: Option<String>,
    ledger_entries: usize,
    ledger_valid: bool,
}

#[derive(Debug, Serialize)]
struct VaultStatusDto {
    ok: bool,
    lock: LockMetadataDto,
    vault_file_present: bool,
    vault_file_bytes: u64,
    lock_file_present: bool,
    lock_file_bytes: u64,
    origins_count: usize,
    payment: PaymentSummaryDto,
}

#[derive(Debug, Serialize)]
struct VaultHealthDto {
    ok: bool,
    healthy: bool,
    lock_state: String,
    lock_enrolled: bool,
    lock_envelope_valid: bool,
    vault_file_present: bool,
    vault_file_bytes: u64,
    lock_file_present: bool,
    lock_file_bytes: u64,
    origins_present: bool,
    origins_valid: bool,
    origins_count: usize,
    payment: PaymentSummaryDto,
    warnings: Vec<String>,
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch.general_category(), GeneralCategory::Format)
                && !vault_health::is_bidi_or_format_char(ch)
        })
        .collect()
}

fn open_verified_dpapi_file(
    profile: &Path,
    file_name: &str,
    subject: &str,
) -> Result<Option<(std::fs::File, u64)>, String> {
    let Some((file, path)) = profile_file::open(profile, &[DATA_DIR_NAME], file_name, subject)?
    else {
        return Ok(None);
    };
    verify_single_link_regular_file(&file, subject, &path)?;
    let len = file
        .metadata()
        .map_err(|err| profile_file::read_error(subject, &path, err))?
        .len();
    if len > MAX_DPAPI_METADATA_BYTES {
        return Err(format!(
            "{subject} 크기가 허용 상한({MAX_DPAPI_METADATA_BYTES}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    Ok(Some((file, len)))
}

fn inspect_lock_metadata(
    profile: &Path,
    lock_file: Option<&(std::fs::File, u64)>,
) -> LockMetadataDto {
    let Some((file, lock_bytes)) = lock_file else {
        return LockMetadataDto {
            state: "uninitialized".to_owned(),
            enrolled: false,
            envelope_valid: true,
            has_master_password: false,
            has_windows_hello: false,
            has_recovery_key: false,
            remaining_idle_secs: None,
            idle_timeout_secs: None,
            backoff_remaining_secs: 0,
            failed_attempts: 0,
        };
    };
    if *lock_bytes == 0 {
        return LockMetadataDto {
            state: "corrupted".to_owned(),
            enrolled: true,
            envelope_valid: false,
            has_master_password: false,
            has_windows_hello: false,
            has_recovery_key: false,
            remaining_idle_secs: None,
            idle_timeout_secs: None,
            backoff_remaining_secs: 0,
            failed_attempts: 0,
        };
    }

    #[cfg(windows)]
    {
        match vault::lock_status_from_envelope_file(profile, file) {
            Ok(lock) => {
                let state = lock["state"].as_str().unwrap_or("unknown").to_owned();
                let enrolled = state != "uninitialized" && state != "unenrolled";
                let envelope_valid = matches!(state.as_str(), "locked" | "unlocked");
                LockMetadataDto {
                    state,
                    enrolled,
                    envelope_valid,
                    has_master_password: lock["hasMasterPassword"].as_bool().unwrap_or(false),
                    has_windows_hello: lock["hasWindowsHello"].as_bool().unwrap_or(false),
                    has_recovery_key: lock["hasRecoveryKey"].as_bool().unwrap_or(false),
                    remaining_idle_secs: lock["remainingIdleSecs"].as_u64(),
                    idle_timeout_secs: lock["idleTimeoutSecs"].as_u64(),
                    backoff_remaining_secs: lock["backoffRemainingSecs"].as_u64().unwrap_or(0),
                    failed_attempts: u32::try_from(lock["failedAttempts"].as_u64().unwrap_or(0))
                        .unwrap_or(u32::MAX),
                }
            }
            Err(_) => LockMetadataDto {
                state: "corrupted".to_owned(),
                enrolled: true,
                envelope_valid: false,
                has_master_password: false,
                has_windows_hello: false,
                has_recovery_key: false,
                remaining_idle_secs: None,
                idle_timeout_secs: None,
                backoff_remaining_secs: 0,
                failed_attempts: 0,
            },
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (profile, file);
        LockMetadataDto {
            state: "locked".to_owned(),
            enrolled: true,
            envelope_valid: true,
            has_master_password: true,
            has_windows_hello: false,
            has_recovery_key: true,
            remaining_idle_secs: None,
            idle_timeout_secs: None,
            backoff_remaining_secs: 0,
            failed_attempts: 0,
        }
    }
}

fn inspect_origins(profile: &Path) -> Result<(bool, bool, usize), String> {
    let Some((file, path)) =
        profile_file::open(profile, &[DATA_DIR_NAME], ORIGINS_FILE, "Vault 오리진 파일")?
    else {
        return Ok((false, true, 0));
    };
    verify_single_link_regular_file(&file, "Vault 오리진 파일", &path)?;
    match vault_health::load_origins_from_reader(file) {
        Ok(store) => Ok((true, true, store.bindings.len())),
        Err(_) => Ok((true, false, 0)),
    }
}

fn inspect_payment_policy(profile: &Path) -> Result<PaymentSummaryDto, String> {
    let Some((file, path)) = profile_file::open(
        profile,
        &[DATA_DIR_NAME],
        PAYMENT_POLICY_FILE,
        "결제 정책 파일",
    )?
    else {
        return Ok(PaymentSummaryDto {
            present: false,
            card_registered: false,
            card_label: None,
            last4: None,
            ledger_entries: 0,
            ledger_valid: true,
        });
    };
    verify_single_link_regular_file(&file, "결제 정책 파일", &path)?;

    let mut bytes = Vec::new();
    file.take((MAX_POLICY_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error("결제 정책 파일", &path, err))?;
    if bytes.len() > MAX_POLICY_FILE_BYTES {
        return Ok(PaymentSummaryDto {
            present: true,
            card_registered: false,
            card_label: None,
            last4: None,
            ledger_entries: 0,
            ledger_valid: false,
        });
    }

    let Ok(store) = serde_json::from_slice::<PaymentPolicyStore>(&bytes) else {
        return Ok(PaymentSummaryDto {
            present: true,
            card_registered: false,
            card_label: None,
            last4: None,
            ledger_entries: 0,
            ledger_valid: false,
        });
    };

    let ledger_valid =
        payment_policy::verify_ledger_chain(&store).is_ok() && store.validate().is_ok();
    let first_card = store.cards.values().next();
    Ok(PaymentSummaryDto {
        present: true,
        card_registered: !store.cards.is_empty(),
        card_label: first_card.map(|card| sanitize_text(&card.label)),
        last4: first_card.map(|card| sanitize_text(&card.last4)),
        ledger_entries: store.ledger.entries.len(),
        ledger_valid,
    })
}

#[derive(Debug, Serialize)]
struct VaultBackupHeaderDto {
    ok: bool,
    format_version: u8,
    file_bytes: u64,
    includes_origins: bool,
    supports_totp: bool,
}

pub(super) fn run_inspect_backup(
    path: &Path,
    output: &mut impl Write,
    as_json: bool,
) -> Result<u8, String> {
    let info = inspect_backup_header(path)?;
    let dto = VaultBackupHeaderDto {
        ok: true,
        format_version: info.format_version,
        file_bytes: info.file_bytes,
        includes_origins: info.includes_origins,
        supports_totp: info.supports_totp,
    };
    let written = if as_json {
        let serialized = serde_json::to_string(&dto)
            .map_err(|_| "백업 헤더 정보를 직렬화하지 못했습니다.".to_owned())?;
        writeln!(output, "{serialized}")
    } else {
        writeln!(
            output,
            "형식 버전\tv{}\n파일 크기\t{}B\n오리진 포함\t{}\nTOTP 지원\t{}",
            dto.format_version,
            dto.file_bytes,
            if dto.includes_origins { "포함" } else { "미포함" },
            if dto.supports_totp { "지원" } else { "미지원" },
        )
    };
    written.map_err(|_| OUTPUT_ERROR.to_owned())?;
    Ok(0)
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<u8, String> {
    if let Command::InspectBackup(ref path) = command {
        return run_inspect_backup(path, output, as_json);
    }

    let vault_file = open_verified_dpapi_file(profile, VAULT_FILE, "Vault 저장소 파일")?;
    let (vault_present, vault_bytes) = vault_file
        .as_ref()
        .map_or((false, 0), |(_, bytes)| (true, *bytes));
    let lock_file = open_verified_dpapi_file(profile, VAULT_LOCK_FILE, "Vault 잠금 파일")?;
    let (lock_present, lock_bytes) = lock_file
        .as_ref()
        .map_or((false, 0), |(_, bytes)| (true, *bytes));
    let lock = inspect_lock_metadata(profile, lock_file.as_ref());
    drop(lock_file);
    drop(vault_file);
    let (origins_present, origins_valid, origins_count) = inspect_origins(profile)?;
    let payment = inspect_payment_policy(profile)?;

    match command {
        Command::Status => {
            let dto = VaultStatusDto {
                ok: true,
                lock,
                vault_file_present: vault_present,
                vault_file_bytes: vault_bytes,
                lock_file_present: lock_present,
                lock_file_bytes: lock_bytes,
                origins_count,
                payment,
            };
            let written = if as_json {
                let serialized = serde_json::to_string(&dto)
                    .map_err(|_| "Vault 상태를 직렬화하지 못했습니다.".to_owned())?;
                writeln!(output, "{serialized}")
            } else {
                writeln!(
                    output,
                    "잠금 상태\t{}\nWindows Hello\t{}\nVault 파일\t{} ({}B)\n오리진 연결\t{}개\n결제 카드\t{}\n결제 원장\t{}건 ({})",
                    dto.lock.state,
                    if dto.lock.has_windows_hello { "활성" } else { "비활성" },
                    if dto.vault_file_present { "존재" } else { "없음" },
                    dto.vault_file_bytes,
                    dto.origins_count,
                    if dto.payment.card_registered {
                        format!(
                            "{} (**** {})",
                            dto.payment.card_label.as_deref().unwrap_or("-"),
                            dto.payment.last4.as_deref().unwrap_or("????")
                        )
                    } else {
                        "미등록".to_owned()
                    },
                    dto.payment.ledger_entries,
                    if dto.payment.ledger_valid { "정상" } else { "손상" },
                )
            };
            written.map_err(|_| OUTPUT_ERROR.to_owned())?;
            Ok(0)
        }
        Command::Health => {
            let mut warnings = Vec::new();
            let mut healthy = true;

            if vault_present && !lock.enrolled {
                warnings.push(
                    "vault.dpapi가 존재하지만 마스터 잠금(vault.lock.dpapi)이 설정되지 않았습니다."
                        .to_owned(),
                );
            }
            if lock_present && !lock.envelope_valid {
                healthy = false;
                warnings.push("vault.lock.dpapi 잠금 봉투가 손상되었거나 읽을 수 없습니다.".to_owned());
            }
            if vault_present && vault_bytes == 0 {
                healthy = false;
                warnings.push("vault.dpapi 파일이 비어 있습니다.".to_owned());
            }
            if origins_present && !origins_valid {
                healthy = false;
                warnings.push("vault.origins.json 파일 형식이 손상되었습니다.".to_owned());
            }
            if payment.present && !payment.ledger_valid {
                healthy = false;
                warnings.push("payment.policy.json 결제 원장 해시 체인 검증에 실패했습니다.".to_owned());
            }

            let dto = VaultHealthDto {
                ok: healthy,
                healthy,
                lock_state: lock.state,
                lock_enrolled: lock.enrolled,
                lock_envelope_valid: lock.envelope_valid,
                vault_file_present: vault_present,
                vault_file_bytes: vault_bytes,
                lock_file_present: lock_present,
                lock_file_bytes: lock_bytes,
                origins_present,
                origins_valid,
                origins_count,
                payment,
                warnings,
            };
            let written: std::io::Result<()> = if as_json {
                let serialized = serde_json::to_string(&dto)
                    .map_err(|_| "Vault 헬스 결과를 직렬화하지 못했습니다.".to_owned())?;
                writeln!(output, "{serialized}")
            } else {
                (|| -> std::io::Result<()> {
                    let tag = if dto.healthy { "PASS" } else { "FAIL" };
                    writeln!(
                        output,
                        "[{tag}]\tlock={}\torigins={}\tpayment_ledger={}/{}",
                        dto.lock_state,
                        dto.origins_count,
                        dto.payment.ledger_entries,
                        if dto.payment.ledger_valid { "valid" } else { "invalid" }
                    )?;
                    for warning in &dto.warnings {
                        writeln!(output, "경고\t{warning}")?;
                    }
                    Ok(())
                })()
            };
            written.map_err(|_| OUTPUT_ERROR.to_owned())?;
            Ok(if healthy { 0 } else { 1 })
        }
        Command::InspectBackup(_) => unreachable!(),
    }
}

/// Ensures serialized JSON never leaks raw cryptographic material keys.
#[cfg(test)]
fn assert_no_secret_fields(raw_json: &str) {
    let val: Value = serde_json::from_str(raw_json).unwrap();
    let lower = raw_json.to_ascii_lowercase();
    for forbidden in [
        "salt_b64",
        "nonce_b64",
        "ciphertext_b64",
        "master_slot",
        "recovery_slot",
        "dek1:",
    ] {
        assert!(
            !lower.contains(forbidden),
            "vault CLI output leaked forbidden field '{forbidden}': {val}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use naru_browser::shell_core::vault::payment_policy::{
        CardBrand, CardPolicy, LedgerOutcome, PaymentPolicyStore,
    };
    use std::{ffi::OsString, fs, path::PathBuf};
    use uuid::Uuid;

    struct TempProfile(PathBuf);
    impl TempProfile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-vault-cli-{}", Uuid::new_v4())))
        }
        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(argv, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }
    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn vault_status_and_health_inspect_metadata_without_decrypting_or_mutating() {
        let profile = TempProfile::new();
        let (code, out, err) = profile.invoke(&["--json", "vault", "status"]);
        assert_eq!(code, 0, "{err}");
        assert_no_secret_fields(&out);
        let st: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(st["lock"]["state"], "uninitialized");
        assert_eq!(st["vault_file_present"], false);
        assert_eq!(st["origins_count"], 0);
        assert_eq!(st["payment"]["card_registered"], false);
        assert_eq!(st["payment"]["ledger_valid"], true);
        assert!(!profile.0.exists());

        // Populate origins, payment policy, and opaque non-decryptable vault.dpapi bytes.
        let naru_dir = profile.0.join(DATA_DIR_NAME);
        fs::create_dir_all(&naru_dir).unwrap();
        fs::write(naru_dir.join(VAULT_FILE), b"OPAQUE_DPAPI_NEVER_DECRYPT").unwrap();
        fs::write(
            naru_dir.join(ORIGINS_FILE),
            serde_json::json!({
                "version": 1,
                "bindings": {
                    "github": {
                        "origin": "https://github.com",
                        "username_label": "dev",
                        "updated_at_unix": 1700000000
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let mut pstore = PaymentPolicyStore::new();
        pstore
            .upsert_card(CardPolicy {
                card_id: "card-main".into(),
                label: "Personal Card".into(),
                last4: "4242".into(),
                brand: CardBrand::Visa,
                exp_month: 12,
                exp_year: 2028,
                currency: "KRW".into(),
                per_tx_limit_minor: 50_000,
                daily_limit_minor: Some(100_000),
                monthly_limit_minor: 300_000,
                allowed_merchants: vec!["https://shop.example.com".into()],
                enabled: true,
            })
            .unwrap();
        pstore
            .ledger
            .append(
                "chk-1",
                "card-main",
                "https://shop.example.com",
                10_000,
                "KRW",
                LedgerOutcome::UserApproved,
                "ok",
                1_795_478_400,
            )
            .unwrap();
        fs::write(
            naru_dir.join(PAYMENT_POLICY_FILE),
            serde_json::to_vec(&pstore).unwrap(),
        )
        .unwrap();

        let (code, out, err) = profile.invoke(&["--json", "vault", "status"]);
        assert_eq!(code, 0, "{err}");
        assert_no_secret_fields(&out);
        let st: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(st["vault_file_present"], true);
        assert_eq!(st["vault_file_bytes"], 26);
        assert_eq!(st["origins_count"], 1);
        assert_eq!(st["payment"]["card_registered"], true);
        assert_eq!(st["payment"]["card_label"], "Personal Card");
        assert_eq!(st["payment"]["last4"], "4242");
        assert_eq!(st["payment"]["ledger_entries"], 1);
        assert_eq!(st["payment"]["ledger_valid"], true);

        let (code, out, err) = profile.invoke(&["--json", "vault", "health"]);
        assert_eq!(code, 0, "{err}");
        assert_no_secret_fields(&out);
        let h: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(h["healthy"], true);
        assert!(!h["warnings"].as_array().unwrap().is_empty());

        // Tamper payment ledger -> vault health detects invalid ledger and exits 1!
        let raw_policy = fs::read_to_string(naru_dir.join(PAYMENT_POLICY_FILE)).unwrap();
        fs::write(
            naru_dir.join(PAYMENT_POLICY_FILE),
            raw_policy.replace("10000", "1"),
        )
        .unwrap();
        let (code, out, _err) = profile.invoke(&["--json", "vault", "health"]);
        assert_eq!(code, 1);
        let tampered: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(tampered["healthy"], false);
        assert_eq!(tampered["payment"]["ledger_valid"], false);

        // Bad args -> exit 2
        assert_eq!(profile.invoke(&["vault"]).0, 2);
        assert_eq!(profile.invoke(&["vault", "unlock"]).0, 2);
        assert_eq!(profile.invoke(&["vault", "status", "extra"]).0, 2);
        assert_eq!(profile.invoke(&["vault", "inspect-backup"]).0, 2);
        assert_eq!(profile.invoke(&["vault", "inspect-backup", "-flag"]).0, 2);
        assert_eq!(profile.invoke(&["vault", "inspect-backup", "bad\u{202E}file"]).0, 2);
    }

    #[test]
    fn vault_inspect_backup_checks_header_without_secrets_and_rejects_invalid_files() {
        let profile = TempProfile::new();
        fs::create_dir_all(&profile.0).unwrap();

        let v3_path = profile.0.join("sample-v3.naruvault");
        let mut bytes = Vec::with_capacity(64);
        bytes.extend_from_slice(b"NARUVLT\x03");
        bytes.extend_from_slice(&[0x11u8; 16]);
        bytes.extend_from_slice(&[0x22u8; 12]);
        bytes.extend_from_slice(&[0x33u8; 28]);
        fs::write(&v3_path, &bytes).unwrap();

        let v3_str = v3_path.to_str().unwrap();
        let (code, out, err) = profile.invoke(&["--json", "vault", "inspect-backup", v3_str]);
        assert_eq!(code, 0, "{err}");
        assert_no_secret_fields(&out);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["format_version"], 3);
        assert_eq!(parsed["file_bytes"], 64);
        assert_eq!(parsed["includes_origins"], true);
        assert_eq!(parsed["supports_totp"], true);

        let missing = profile.0.join("missing.naruvault");
        let (code, _, _) =
            profile.invoke(&["--json", "vault", "inspect-backup", missing.to_str().unwrap()]);
        assert_eq!(code, 1);

        let bad_magic = profile.0.join("bad.naruvault");
        fs::write(&bad_magic, vec![0u8; 64]).unwrap();
        let (code, _, _) = profile.invoke(&[
            "--json",
            "vault",
            "inspect-backup",
            bad_magic.to_str().unwrap(),
        ]);
        assert_eq!(code, 1);
    }
}
