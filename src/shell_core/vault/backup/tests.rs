use std::{sync::Barrier, thread};

use super::*;
use crate::agent_rt::test_support::TestDir;

fn passphrase(text: &str) -> Secret {
    Secret(text.encode_utf16().flat_map(u16::to_le_bytes).collect())
}

fn protected(value: &[u8]) -> String {
    STANDARD.encode(credentials::protect(value, true).unwrap())
}

fn unprotect(value: &str) -> Secret {
    let sealed = STANDARD.decode(value).unwrap();
    Secret(credentials::protect(&sealed, false).unwrap())
}

#[test]
fn vault_backup_round_trips_into_another_profile_and_skips_existing_names() {
    let original = TestDir::new();
    let destination = TestDir::new();
    let file = original.path().join("source.naruvault");
    let second = original.path().join("second.naruvault");
    let pass = passphrase("  이 암호의 앞뒤 공백도 정확히  ");
    let fixture = passphrase("이 항목의 테스트 비밀🔒");
    let raw_utf16 = Secret(vec![0, 0xd8, 0x25, 0, 0xfd, 0xdb]);
    let entries = Entries::from([
        ("중복 이름".into(), protected(&fixture.0)),
        ("UTF-16 항목".into(), protected(&raw_utf16.0)),
    ]);
    assert_eq!(export(&entries, &pass, &file).unwrap(), 2);
    assert_eq!(export(&entries, &pass, &second).unwrap(), 2);
    let bytes = fs::read(&file).unwrap();
    let other = fs::read(second).unwrap();
    assert!(bytes.starts_with(MAGIC_V1));
    assert_ne!(
        &bytes[MAGIC_V1.len()..NONCE_START],
        &other[MAGIC_V1.len()..NONCE_START]
    );
    assert_ne!(
        &bytes[NONCE_START..HEADER_BYTES],
        &other[NONCE_START..HEADER_BYTES]
    );
    for value in [
        fixture.0.as_slice(),
        pass.0.as_slice(),
        "UTF-16 항목".as_bytes(),
    ] {
        assert!(!bytes.windows(value.len()).any(|part| part == value));
    }
    assert_eq!(export(&entries, &pass, &file).unwrap_err(), EXISTS);
    assert_eq!(fs::read(&file).unwrap(), bytes);

    let local = passphrase("기기에 남길 기존 비밀");
    let mut target = Entries::from([("중복 이름".into(), protected(&local.0))]);
    assert_eq!(restore(&mut target, &pass, &file).unwrap(), (1, 1));
    let destination_file = destination.path().join("vault.dpapi");
    credentials::save(&destination_file, &target).unwrap();
    let reopened: Entries = credentials::load(&destination_file).unwrap().unwrap();
    assert_eq!(unprotect(&reopened["중복 이름"]).0, local.0);
    assert_eq!(unprotect(&reopened["UTF-16 항목"]).0, raw_utf16.0);
}

#[test]
fn vault_backup_preserves_enrollment_types_in_mixed_archives() {
    let dir = TestDir::new();
    let file = dir.path().join("mixed.naruvault");
    let tampered = dir.path().join("tampered.naruvault");
    let pass = passphrase("백업 형식을 확인할 시험 암호");
    let enrollment = passphrase("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    let ordinary = protected(&enrollment.0);
    let typed = format!("{TOTP_PREFIX}{ordinary}");
    let entries = Entries::from([
        ("ordinary".into(), ordinary.clone()),
        ("totp".into(), typed.clone()),
        ("existing".into(), typed),
    ]);
    assert_eq!(export(&entries, &pass, &file).unwrap(), 3);
    let mut bytes = fs::read(&file).unwrap();
    assert!(bytes.starts_with(MAGIC_V2));
    assert!(!bytes
        .windows(enrollment.0.len())
        .any(|part| part == enrollment.0));

    let mut restored = Entries::from([("existing".into(), ordinary.clone())]);
    bytes[..MAGIC_V1.len()].copy_from_slice(MAGIC_V1);
    fs::write(&tampered, &bytes).unwrap();
    assert_eq!(
        restore(&mut restored, &pass, &tampered).unwrap_err(),
        FORMAT
    );
    assert_eq!(restored.len(), 1);
    assert_eq!(restore(&mut restored, &pass, &file).unwrap(), (2, 1));
    assert_eq!(restored["existing"], ordinary);
    assert_eq!(unprotect(&restored["ordinary"]).0, enrollment.0);
    let encoded = restored["totp"].strip_prefix(TOTP_PREFIX).unwrap();
    assert_eq!(unprotect(encoded).0, enrollment.0);
}

#[test]
fn vault_backup_rejects_invalid_totp_enrollments() {
    let invalid = passphrase("invalid!");
    let entries = Entries::from([(
        "seed".into(),
        format!("{TOTP_PREFIX}{}", protected(&invalid.0)),
    )]);
    assert_eq!(encode(&entries).err().unwrap(), VAULT_VALUE);

    let mut plain = Secret(vec![1, 1, 0]);
    plain
        .0
        .extend_from_slice(&(TOTP_FLAG | invalid.0.len() as u16).to_le_bytes());
    plain.0.push(b'a');
    plain.0.extend_from_slice(&invalid.0);
    assert_eq!(decode(&plain.0, FormatVersion::V2).err().unwrap(), FORMAT);
    let valid = passphrase("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    plain.0[3..5].copy_from_slice(&(TOTP_FLAG | valid.0.len() as u16).to_le_bytes());
    plain.0.truncate(6);
    plain.0.extend_from_slice(&valid.0);
    assert!(decode(&plain.0, FormatVersion::V2).is_ok());
    assert_eq!(decode(&plain.0, FormatVersion::V1).err().unwrap(), FORMAT);
}

#[test]
fn vault_backup_rejects_wrong_passphrase_damage_and_overflow_before_merge() {
    let dir = TestDir::new();
    let file = dir.path().join("source.naruvault");
    let damaged = dir.path().join("damaged.naruvault");
    let oversize = dir.path().join("large.naruvault");
    let pass = passphrase("복구 암호 두 단어와 여러 단위");
    let value = passphrase("합성 시험 항목");
    let encoded = protected(&value.0);
    let mut destination: Entries = (0..MAX_NAMES - 1)
        .map(|i| (format!("기존 {i}"), encoded.clone()))
        .collect();
    let before = destination.clone();
    let entries = Entries::from([
        ("새 이름".into(), encoded.clone()),
        ("다른 새 이름".into(), encoded),
    ]);
    assert_eq!(export(&Entries::new(), &pass, &file).unwrap_err(), EMPTY);
    assert!(!file.exists());
    export(&entries, &pass, &file).unwrap();
    assert_eq!(
        restore(
            &mut destination,
            &passphrase("다른 암호 두 단어와 여러 단위"),
            &file
        )
        .unwrap_err(),
        FORMAT
    );
    let mut bytes = fs::read(&file).unwrap();
    fs::write(&damaged, &bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(
        restore(&mut destination, &pass, &damaged).unwrap_err(),
        FORMAT
    );
    bytes[MAGIC_V1.len()] ^= 1;
    fs::write(&damaged, &bytes).unwrap();
    assert_eq!(
        restore(&mut destination, &pass, &damaged).unwrap_err(),
        FORMAT
    );
    File::create(&oversize)
        .unwrap()
        .set_len((MAX_FILE_BYTES + 1) as u64)
        .unwrap();
    assert_eq!(
        restore(&mut destination, &pass, &oversize).unwrap_err(),
        FORMAT
    );
    assert_eq!(
        restore(&mut destination, &pass, &file).unwrap_err(),
        format!("복원하면 Vault의 최대 항목 수({MAX_NAMES}개)를 초과합니다.")
    );
    assert_eq!(destination, before);
}

#[test]
fn vault_backup_accepts_the_maximum_file_and_rejects_duplicate_records() {
    let dir = TestDir::new();
    let file = dir.path().join("max.naruvault");
    let pass = passphrase("백업 형식 최대 크기 확인 암호");
    let value = Secret(vec![0x51; MAX_VALUE_BYTES]);
    let encoded = protected(&value.0);
    let entries: Entries = (0..MAX_NAMES)
        .map(|i| {
            (
                format!(
                    "{}{}",
                    "🔒".repeat(MAX_NAME_CHARS - 1),
                    char::from_u32(0x1f600 + i as u32).unwrap()
                ),
                encoded.clone(),
            )
        })
        .collect();
    assert_eq!(export(&entries, &pass, &file).unwrap(), MAX_NAMES);
    assert_eq!(
        fs::metadata(&file).unwrap().len(),
        MAX_V1_V2_FILE_BYTES as u64
    );
    let mut restored = Entries::new();
    assert_eq!(
        restore(&mut restored, &pass, &file).unwrap(),
        (MAX_NAMES, 0)
    );
    assert!(restored.keys().eq(entries.keys()));
    assert_eq!(unprotect(restored.values().next().unwrap()).0, value.0);

    let mut duplicate = Secret(Vec::with_capacity(15));
    duplicate.0.push(2);
    for _ in 0..2 {
        duplicate.0.extend([1, 0, 2, 0, b'a', b'b', 0]);
    }
    assert_eq!(
        decode(&duplicate.0, FormatVersion::V1).err().unwrap(),
        FORMAT
    );
}

#[test]
fn vault_backup_publish_leaves_one_complete_file_when_writers_race() {
    let dir = TestDir::new();
    let path = dir.path().join("new.naruvault");
    let first = b"encrypted block A";
    let second = b"encrypted block B";
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let left = scope.spawn(|| {
            barrier.wait();
            write_new(&path, b"header", first)
        });
        let right = scope.spawn(|| {
            barrier.wait();
            write_new(&path, b"header", second)
        });
        (left.join().unwrap(), right.join().unwrap())
    });
    let saved = fs::read(&path).unwrap();
    assert!(saved.starts_with(b"header"));
    match (left, right) {
        (Ok(()), Err(error)) => {
            assert_eq!(error, EXISTS);
            assert_eq!(&saved[b"header".len()..], first);
        }
        (Err(error), Ok(())) => {
            assert_eq!(error, EXISTS);
            assert_eq!(&saved[b"header".len()..], second);
        }
        result => panic!("expected one writer to succeed: {result:?}"),
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn vault_backup_v3_round_trips_origins_repairs_missing_and_blocks_downgrade() {
    let dir = TestDir::new();
    let v3_file = dir.path().join("with-origins.naruvault");
    let downgraded_file = dir.path().join("downgraded-v2.naruvault");
    let pass = passphrase("v3 백업 오리진 검증 암호 2026");
    let pw = passphrase("SuperSecretValue!99");
    let totp_seed = passphrase("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

    let entries = Entries::from([
        ("GitHub".into(), protected(&pw.0)),
        ("GitHub (TOTP)".into(), format!("{TOTP_PREFIX}{}", protected(&totp_seed.0))),
        ("LocalOnly".into(), protected(&pw.0)),
    ]);
    let mut origins = VaultOriginsStore::default();
    origins.bindings.insert(
        "GitHub".into(),
        OriginBinding {
            origin: "https://github.com".into(),
            username_label: Some("octocat".into()),
            updated_at_unix: 1_750_000_001,
        },
    );
    origins.bindings.insert(
        "GitHub (TOTP)".into(),
        OriginBinding {
            origin: "https://github.com".into(),
            username_label: None,
            updated_at_unix: 1_750_000_002,
        },
    );
    // Orphan binding for an entry not in `entries` must not be exported
    origins.bindings.insert(
        "MissingEntry".into(),
        OriginBinding {
            origin: "https://orphan.example".into(),
            username_label: None,
            updated_at_unix: 1_750_000_003,
        },
    );

    assert_eq!(
        export_with_origins_and_dek(&entries, Some(&origins), &pass, &v3_file, None).unwrap(),
        3
    );

    let raw = fs::read(&v3_file).unwrap();
    assert!(raw.starts_with(MAGIC_V3));
    for forbidden in [
        "https://github.com".as_bytes(),
        "octocat".as_bytes(),
        pw.0.as_slice(),
        totp_seed.0.as_slice(),
    ] {
        assert!(!raw.windows(forbidden.len()).any(|w| w == forbidden));
    }

    // Header inspection returns v3 metadata without decrypting
    let header = inspect_backup_header(&v3_file).unwrap();
    assert_eq!(
        header,
        BackupHeaderInfo {
            format_version: 3,
            file_bytes: raw.len() as u64,
            includes_origins: true,
            supports_totp: true,
        }
    );

    // AAD downgrade attack (v3 -> v2 magic flip) fails tag check cleanly without mutating targets
    let mut downgraded = raw.clone();
    downgraded[..MAGIC_V3.len()].copy_from_slice(MAGIC_V2);
    fs::write(&downgraded_file, &downgraded).unwrap();
    let mut target_entries = Entries::new();
    let mut target_origins = VaultOriginsStore::default();
    assert_eq!(
        restore_with_origins_and_dek(
            &mut target_entries,
            &mut target_origins,
            &pass,
            &downgraded_file,
            None,
        )
        .unwrap_err(),
        FORMAT
    );
    assert!(target_entries.is_empty());
    assert!(target_origins.bindings.is_empty());

    // Restore into clean profile imports all entries and both origins
    let outcome = restore_with_origins_and_dek(
        &mut target_entries,
        &mut target_origins,
        &pass,
        &v3_file,
        None,
    )
    .unwrap();
    assert_eq!(
        outcome,
        RestoreOutcome {
            imported: 3,
            skipped: 0,
            origins_imported: 2,
            origins_repaired: 0,
            format_version: 3,
        }
    );
    assert_eq!(target_origins.bindings["GitHub"].origin, "https://github.com");
    assert_eq!(
        target_origins.bindings["GitHub"].username_label.as_deref(),
        Some("octocat")
    );
    assert_eq!(target_origins.bindings["GitHub"].updated_at_unix, 1_750_000_001);
    assert_eq!(
        target_origins.bindings["GitHub (TOTP)"].origin,
        "https://github.com"
    );
    assert!(!target_origins.bindings.contains_key("MissingEntry"));

    // Restore into profile with existing password but MISSING origin binding repairs origin
    // without overwriting existing password or consuming a new slot.
    let kept_local = passphrase("KeepLocalSecret!777");
    let mut repair_entries = Entries::from([("GitHub".into(), protected(&kept_local.0))]);
    let mut repair_origins = VaultOriginsStore::default();
    let repair_outcome = restore_with_origins_and_dek(
        &mut repair_entries,
        &mut repair_origins,
        &pass,
        &v3_file,
        None,
    )
    .unwrap();
    assert_eq!(
        repair_outcome,
        RestoreOutcome {
            imported: 2,
            skipped: 1,
            origins_imported: 1,
            origins_repaired: 1,
            format_version: 3,
        }
    );
    assert_eq!(unprotect(&repair_entries["GitHub"]).0, kept_local.0);
    assert_eq!(
        repair_origins.bindings["GitHub"].origin,
        "https://github.com"
    );
    assert_eq!(
        repair_origins.bindings["GitHub"].username_label.as_deref(),
        Some("octocat")
    );
}

#[test]
fn vault_backup_decode_enforces_strict_cursor_alignment_and_origin_validation() {
    // 1. Trailing byte rejected on v1, v2, and v3
    let mut v1_trailing = vec![1, 1, 0, 2, 0, b'a', b'x', 0, 0xFF];
    assert_eq!(
        decode(&v1_trailing, FormatVersion::V1).err().unwrap(),
        FORMAT
    );
    assert_eq!(
        decode(&v1_trailing, FormatVersion::V2).err().unwrap(),
        FORMAT
    );
    v1_trailing.pop();
    assert!(decode(&v1_trailing, FormatVersion::V1).is_ok());

    // Valid v3 payload with 0 origins + 1 trailing byte -> rejected
    let mut v3_zero_origins = v1_trailing.clone();
    v3_zero_origins.push(0); // origin_count = 0
    assert!(decode(&v3_zero_origins, FormatVersion::V3).is_ok());
    v3_zero_origins.push(0x00); // 1 trailing byte
    assert_eq!(
        decode(&v3_zero_origins, FormatVersion::V3).err().unwrap(),
        FORMAT
    );

    // 2. Odd UTF-16LE value byte length rejected
    let odd_val = vec![1, 1, 0, 3, 0, b'a', b'x', 0, b'y'];
    assert_eq!(decode(&odd_val, FormatVersion::V3).err().unwrap(), FORMAT);

    // 3. v3 origin referencing missing entry name rejected
    let mut bad_ref = v1_trailing.clone();
    bad_ref.push(1); // origin_count = 1
    let missing_name = b"b";
    let origin = b"https://example.com";
    bad_ref.extend_from_slice(&(missing_name.len() as u16).to_le_bytes());
    bad_ref.extend_from_slice(&(origin.len() as u16).to_le_bytes());
    bad_ref.extend_from_slice(&0u16.to_le_bytes());
    bad_ref.extend_from_slice(&1_700_000_000u64.to_le_bytes());
    bad_ref.extend_from_slice(missing_name);
    bad_ref.extend_from_slice(origin);
    assert_eq!(decode(&bad_ref, FormatVersion::V3).err().unwrap(), FORMAT);

    // 4. v3 origin with insecure non-loopback HTTP scheme rejected
    let mut bad_scheme = v1_trailing.clone();
    bad_scheme.push(1);
    let ok_name = b"a";
    let insecure = b"http://evil.example";
    bad_scheme.extend_from_slice(&(ok_name.len() as u16).to_le_bytes());
    bad_scheme.extend_from_slice(&(insecure.len() as u16).to_le_bytes());
    bad_scheme.extend_from_slice(&0u16.to_le_bytes());
    bad_scheme.extend_from_slice(&1_700_000_000u64.to_le_bytes());
    bad_scheme.extend_from_slice(ok_name);
    bad_scheme.extend_from_slice(insecure);
    assert_eq!(
        decode(&bad_scheme, FormatVersion::V3).err().unwrap(),
        FORMAT
    );

    // 5. v3 origin with BiDi override character in username_label rejected
    let mut bad_user = v1_trailing;
    bad_user.push(1);
    let bidi_user = "alice\u{202E}bob".as_bytes();
    bad_user.extend_from_slice(&(ok_name.len() as u16).to_le_bytes());
    bad_user.extend_from_slice(&(origin.len() as u16).to_le_bytes());
    bad_user.extend_from_slice(&(bidi_user.len() as u16).to_le_bytes());
    bad_user.extend_from_slice(&1_700_000_000u64.to_le_bytes());
    bad_user.extend_from_slice(ok_name);
    bad_user.extend_from_slice(origin);
    bad_user.extend_from_slice(bidi_user);
    assert_eq!(decode(&bad_user, FormatVersion::V3).err().unwrap(), FORMAT);
}

#[test]
fn inspect_backup_header_enforces_size_magic_and_anti_hardlink_boundaries() {
    let dir = TestDir::new();
    let pass = passphrase("헤더 검사 경계값 테스트 암호");
    let pw = passphrase("HeaderCheckSecret!12");
    let v1_file = dir.path().join("v1.naruvault");
    let entries = Entries::from([("Item".into(), protected(&pw.0))]);
    export(&entries, &pass, &v1_file).unwrap();

    let v1_info = inspect_backup_header(&v1_file).unwrap();
    assert_eq!(v1_info.format_version, 1);
    assert!(!v1_info.includes_origins);
    assert!(!v1_info.supports_totp);

    // Too small (< 52 bytes) rejected
    let tiny = dir.path().join("tiny.naruvault");
    let mut tiny_bytes = vec![0u8; MIN_FILE_BYTES - 1];
    tiny_bytes[..MAGIC_V1.len()].copy_from_slice(MAGIC_V1);
    fs::write(&tiny, &tiny_bytes).unwrap();
    assert_eq!(inspect_backup_header(&tiny).unwrap_err(), FORMAT);

    // Exact 52-byte minimum header+tag accepted by header inspector (still rejected by decrypt)
    let min_file = dir.path().join("min52.naruvault");
    let mut min_bytes = vec![0u8; MIN_FILE_BYTES];
    min_bytes[..MAGIC_V2.len()].copy_from_slice(MAGIC_V2);
    fs::write(&min_file, &min_bytes).unwrap();
    let min_info = inspect_backup_header(&min_file).unwrap();
    assert_eq!(
        min_info,
        BackupHeaderInfo {
            format_version: 2,
            file_bytes: MIN_FILE_BYTES as u64,
            includes_origins: false,
            supports_totp: true,
        }
    );

    // Unknown magic rejected
    let bad_magic = dir.path().join("bad-magic.naruvault");
    let mut bad_bytes = vec![0u8; 64];
    bad_bytes[..8].copy_from_slice(b"NARUVLT\x04");
    fs::write(&bad_magic, &bad_bytes).unwrap();
    assert_eq!(inspect_backup_header(&bad_magic).unwrap_err(), FORMAT);

    // Hardlinked backup file rejected on Windows NTFS (`nNumberOfLinks > 1`)
    #[cfg(windows)]
    {
        let linked = dir.path().join("hardlink.naruvault");
        fs::hard_link(&v1_file, &linked).unwrap();
        assert_eq!(inspect_backup_header(&linked).unwrap_err(), HARDLINK_ERR);
        let mut target = Entries::new();
        assert_eq!(
            restore(&mut target, &pass, &linked).unwrap_err(),
            HARDLINK_ERR
        );
    }
}
