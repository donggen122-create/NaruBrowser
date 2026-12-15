//! Only Naru-owned records. OAuth secrets are DPAPI encrypted on Windows,
//! and stored in the OS keychain/keyring on macOS and Linux.
#[cfg(any(not(windows), test))]
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

#[cfg(any(not(windows), test))]
const OS_SECRET_PREFIX: &[u8] = b"NARU_OS_SECRET_V1:";
#[cfg(not(windows))]
const OS_SECRET_SERVICE: &str = "com.naru.browser.credentials";

fn wipe_bytes(buf: &mut Vec<u8>) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    buf.clear();
}

#[cfg(any(not(windows), test))]
fn wipe_string(buf: &mut String) {
    // SAFETY: Overwriting bytes with 0x00 keeps UTF-8 valid before clearing/dropping.
    let bytes = unsafe { buf.as_bytes_mut() };
    for b in bytes.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    buf.clear();
}

#[cfg(any(not(windows), test))]
pub(crate) trait OsSecretStore {
    fn store_secret(&self, id: &str, payload_b64: &str) -> Result<(), String>;
    fn load_secret(&self, id: &str) -> Result<String, String>;
}

#[cfg(any(not(windows), test))]
pub(crate) fn validate_secret_entry_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("인증 저장소 식별자 형식이 올바르지 않습니다.".into());
    }
    Ok(())
}

#[cfg(any(not(windows), test))]
pub(crate) fn validate_base64_payload(payload_b64: &str) -> Result<(), String> {
    if !payload_b64
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("저장된 인증 자료 형식이 올바르지 않습니다.".into());
    }
    Ok(())
}

#[cfg(any(not(windows), test))]
pub(crate) fn seal_with_store(data: &[u8], store: &dyn OsSecretStore) -> Result<Vec<u8>, String> {
    let entry_id = uuid::Uuid::new_v4().to_string();
    validate_secret_entry_id(&entry_id)?;
    let mut payload_b64 = STANDARD.encode(data);
    let store_res = store.store_secret(&entry_id, &payload_b64);
    wipe_string(&mut payload_b64);
    store_res?;
    let mut envelope = Vec::with_capacity(OS_SECRET_PREFIX.len() + entry_id.len());
    envelope.extend_from_slice(OS_SECRET_PREFIX);
    envelope.extend_from_slice(entry_id.as_bytes());
    Ok(envelope)
}

#[cfg(any(not(windows), test))]
pub(crate) fn open_with_store(envelope: &[u8], store: &dyn OsSecretStore) -> Result<Vec<u8>, String> {
    let rest = envelope
        .strip_prefix(OS_SECRET_PREFIX)
        .ok_or_else(|| "인증 저장소 봉투 형식이 올바르지 않습니다.".to_owned())?;
    let entry_id = std::str::from_utf8(rest)
        .map_err(|_| "인증 저장소 식별자 인코딩이 올바르지 않습니다.".to_owned())?;
    validate_secret_entry_id(entry_id)?;
    let mut payload_b64 = store.load_secret(entry_id)?;
    let decoded = {
        let trimmed = payload_b64.trim_end_matches(['\r', '\n']);
        validate_base64_payload(trimmed)
            .and_then(|()| STANDARD.decode(trimmed).map_err(|_| "저장된 인증 자료가 손상되었습니다.".to_owned()))
    };
    wipe_string(&mut payload_b64);
    decoded
}

pub fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("나루 인증 파일을 읽지 못했습니다.".into()),
    };
    load_from_file(&file).map(Some)
}

/// Reads and DPAPI-unprotects a credential envelope from an already-opened verified `File` handle.
pub fn load_from_file<T: DeserializeOwned>(file: &fs::File) -> Result<T, String> {
    let mut data = Vec::new();
    file.take(262_145)
        .read_to_end(&mut data)
        .map_err(|_| "나루 인증 파일 읽기에 실패했습니다.")?;
    if data.len() > 262_144 {
        return Err("나루 인증 파일 크기가 올바르지 않습니다.".into());
    }
    let mut plain = protect(&data, false)?;
    let parsed = serde_json::from_slice(&plain)
        .map_err(|_| "나루 인증 파일이 손상되었습니다. 원본을 보존했습니다.".into());
    wipe_bytes(&mut plain);
    drop(plain);
    parsed
}
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let mut plain = serde_json::to_vec(value).map_err(|_| "인증 기록을 변환하지 못했습니다.")?;
    let data = protect(&plain, true);
    wipe_bytes(&mut plain);
    drop(plain);
    let data = data?;
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|_| "임시 인증 파일을 만들지 못했습니다.")?;
        file.write_all(&data)
            .and_then(|_| file.sync_all())
            .map_err(|_| "인증 파일을 기록하지 못했습니다.")?;
        drop(file);
        replace(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// DPAPI for this Windows user: `encrypt` seals `data`, otherwise it is
/// opened. Also used by the MCP server store (`crate::mcp_client`).
#[cfg(windows)]
pub(crate) fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{LocalFree, HLOCAL},
            Security::Cryptography::{
                CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
            },
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| "인증 자료가 너무 큽니다.")?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let result = if encrypt {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        result.map_err(|_| "Windows 사용자 인증 저장소를 열지 못했습니다.")?;
        let bytes = if output.cbData == 0 {
            Vec::new()
        } else {
            let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let bytes = buffer.to_vec();
            if !encrypt {
                // DPAPI owns a second copy of the plaintext until LocalFree.
                for byte in buffer {
                    std::ptr::write_volatile(byte, 0);
                }
            }
            bytes
        };
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(bytes)
    }
}
#[cfg(target_os = "macos")]
struct MacKeychainStore;

#[cfg(target_os = "macos")]
impl OsSecretStore for MacKeychainStore {
    fn store_secret(&self, id: &str, payload_b64: &str) -> Result<(), String> {
        use std::process::{Command, Stdio};
        validate_secret_entry_id(id)?;
        validate_base64_payload(payload_b64)?;
        let mut child = Command::new("/usr/bin/security")
            .args(["-i"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "macOS 키체인(security)을 실행할 수 없습니다.".to_owned())?;
        let w_arg = if payload_b64.is_empty() { "\"\"" } else { payload_b64 };
        let mut script = format!(
            "add-generic-password -U -a {id} -s {OS_SECRET_SERVICE} -w {w_arg}\n"
        );
        let write_res = if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "security stdin unavailable",
            ))
        };
        wipe_string(&mut script);
        drop(script);
        if write_res.is_err() {
            let _ = child.wait();
            return Err("macOS 키체인에 인증 정보를 기록하지 못했습니다.".into());
        }
        let out = child
            .wait_with_output()
            .map_err(|_| "macOS 키체인 응답을 확인하지 못했습니다.".to_owned())?;
        if !out.status.success() {
            return Err("macOS 키체인 저장에 실패했습니다.".into());
        }
        Ok(())
    }

    fn load_secret(&self, id: &str) -> Result<String, String> {
        use std::process::{Command, Stdio};
        validate_secret_entry_id(id)?;
        let mut out = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-a",
                id,
                "-s",
                OS_SECRET_SERVICE,
                "-w",
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|_| "macOS 키체인(security)을 실행할 수 없습니다.".to_owned())?;
        if !out.status.success() {
            wipe_bytes(&mut out.stdout);
            return Err("macOS 키체인에서 인증 정보를 찾지 못했습니다.".into());
        }
        let mut text = String::from_utf8(std::mem::take(&mut out.stdout))
            .map_err(|_| "macOS 키체인 응답 형식이 올바르지 않습니다.".to_owned())?;
        let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
        wipe_string(&mut text);
        drop(text);
        Ok(trimmed)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
struct LinuxSecretToolStore;

#[cfg(all(unix, not(target_os = "macos")))]
impl OsSecretStore for LinuxSecretToolStore {
    fn store_secret(&self, id: &str, payload_b64: &str) -> Result<(), String> {
        use std::process::{Command, Stdio};
        validate_secret_entry_id(id)?;
        validate_base64_payload(payload_b64)?;
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label=NaruBrowserCredential",
                "service",
                OS_SECRET_SERVICE,
                "account",
                id,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| {
                "리눅스 키체인(secret-tool)을 사용할 수 없습니다. Secret Service(gnome-keyring/kwallet) 설치 및 실행 상태를 확인해 주세요."
                    .to_owned()
            })?;
        let write_res = if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(payload_b64.as_bytes())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "secret-tool stdin unavailable",
            ))
        };
        if write_res.is_err() {
            let _ = child.wait();
            return Err(
                "리눅스 키체인(secret-tool)에 인증 정보를 기록할 수 없습니다.".into(),
            );
        }
        let out = child.wait_with_output().map_err(|_| {
            "리눅스 키체인(secret-tool) 응답을 확인할 수 없습니다.".to_owned()
        })?;
        if !out.status.success() {
            return Err(
                "리눅스 키체인(secret-tool)을 사용할 수 없습니다. 키체인이 잠금 해제되어 있는지 확인해 주세요."
                    .into(),
            );
        }
        Ok(())
    }

    fn load_secret(&self, id: &str) -> Result<String, String> {
        use std::process::{Command, Stdio};
        validate_secret_entry_id(id)?;
        let mut out = Command::new("secret-tool")
            .args(["lookup", "service", OS_SECRET_SERVICE, "account", id])
            .stdin(Stdio::null())
            .output()
            .map_err(|_| {
                "리눅스 키체인(secret-tool)을 사용할 수 없습니다. Secret Service(gnome-keyring/kwallet) 설치 및 실행 상태를 확인해 주세요."
                    .to_owned()
            })?;
        if !out.status.success() {
            wipe_bytes(&mut out.stdout);
            return Err(
                "리눅스 키체인(secret-tool)을 사용할 수 없거나 인증 정보를 찾지 못했습니다."
                    .into(),
            );
        }
        let mut text = String::from_utf8(std::mem::take(&mut out.stdout))
            .map_err(|_| "리눅스 키체인(secret-tool) 응답 형식이 올바르지 않습니다.".to_owned())?;
        let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
        wipe_string(&mut text);
        drop(text);
        Ok(trimmed)
    }
}

#[cfg(not(windows))]
pub(crate) fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "macos")]
    let store = MacKeychainStore;
    #[cfg(all(unix, not(target_os = "macos")))]
    let store = LinuxSecretToolStore;
    #[cfg(not(unix))]
    {
        let _ = (data, encrypt);
        return Err("이 운영체제의 OS 키체인 저장소를 지원하지 않습니다.".into());
    }
    #[cfg(unix)]
    if encrypt {
        seal_with_store(data, &store)
    } else {
        open_with_store(data, &store)
    }
}

#[cfg(windows)]
fn replace(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err("인증 경로가 올바르지 않습니다.".into());
    }
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
        Err("인증 파일 교체에 실패했습니다. 이전 파일을 보존했습니다.".into())
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn replace(source: &Path, target: &Path) -> Result<(), String> {
    fs::rename(source, target).map_err(|_| "인증 파일 교체 실패".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn windows_dpapi_roundtrip_does_not_store_plain_json() {
        let plain = b"{\"test_fixture\":\"not-a-real-token\"}";
        let encrypted = protect(plain, true).unwrap();
        assert_ne!(encrypted, plain);
        assert_eq!(protect(&encrypted, false).unwrap(), plain);
        assert!(protect(b"corrupted", false).is_err());
    }
}

#[cfg(test)]
mod os_store_tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};

    #[derive(Default)]
    struct MockOsSecretStore {
        entries: Mutex<BTreeMap<String, String>>,
    }

    impl OsSecretStore for MockOsSecretStore {
        fn store_secret(&self, id: &str, payload_b64: &str) -> Result<(), String> {
            validate_secret_entry_id(id)?;
            validate_base64_payload(payload_b64)?;
            self.entries
                .lock()
                .unwrap()
                .insert(id.to_owned(), payload_b64.to_owned());
            Ok(())
        }

        fn load_secret(&self, id: &str) -> Result<String, String> {
            validate_secret_entry_id(id)?;
            self.entries
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| "키체인 항목을 찾지 못했습니다.".to_owned())
        }
    }

    #[test]
    fn seal_and_open_with_mock_store_roundtrip() {
        let store = MockOsSecretStore::default();
        let plain = b"{\"token\":\"fixture-secret-value\"}";
        let envelope = seal_with_store(plain, &store).expect("seal");
        assert!(envelope.starts_with(OS_SECRET_PREFIX));
        let entry_id = std::str::from_utf8(&envelope[OS_SECRET_PREFIX.len()..]).unwrap();
        assert!(uuid::Uuid::parse_str(entry_id).is_ok());
        assert!(!envelope.windows(plain.len()).any(|w| w == plain));
        assert_eq!(open_with_store(&envelope, &store).expect("open"), plain);

        let empty_env = seal_with_store(b"", &store).expect("seal empty");
        assert_eq!(open_with_store(&empty_env, &store).expect("open empty"), b"");
    }

    #[test]
    fn open_with_store_rejects_bad_prefix() {
        let store = MockOsSecretStore::default();
        assert!(open_with_store(b"WRONG_PREFIX:11111111-1111-4111-8111-111111111111", &store).is_err());
        assert!(open_with_store(b"{\"plaintext\":true}", &store).is_err());
    }

    #[test]
    fn entry_id_rejects_injection_characters() {
        let store = MockOsSecretStore::default();
        let long_id = "a".repeat(65);
        for bad_id in [
            "",
            "id\nadd-generic-password",
            "id\r\n",
            "id;rm -rf /",
            "../escape",
            "id with spaces",
            "id\"quote",
            long_id.as_str(),
        ] {
            assert!(validate_secret_entry_id(bad_id).is_err(), "accepted {bad_id:?}");
            let mut env = OS_SECRET_PREFIX.to_vec();
            env.extend_from_slice(bad_id.as_bytes());
            assert!(open_with_store(&env, &store).is_err());
        }
    }

    #[test]
    fn open_with_store_rejects_corrupted_base64() {
        let store = MockOsSecretStore::default();
        let id = "11111111-1111-4111-8111-111111111111";
        store
            .entries
            .lock()
            .unwrap()
            .insert(id.to_owned(), "!!!corrupted-not-base64!!!".to_owned());
        let env = format!("NARU_OS_SECRET_V1:{id}");
        assert!(open_with_store(env.as_bytes(), &store).is_err());
    }

    #[test]
    fn open_with_store_rejects_missing_keyring_entry() {
        let store = MockOsSecretStore::default();
        let env = b"NARU_OS_SECRET_V1:22222222-2222-4222-8222-222222222222";
        assert!(open_with_store(env, &store).is_err());
    }
}
