use super::{Secret, MAX_VALUE_BYTES};
use percent_encoding::percent_decode_str;
use ring::hmac;
use std::collections::BTreeMap;
use std::mem::{size_of, MaybeUninit};

const INVALID: &str = "올바른 TOTP 설정 키 또는 otpauth://totp 주소를 입력해 주세요.";
const DEFAULT_PERIOD: u64 = 30;
const MAX_PERIOD: u64 = 300;

struct Setup {
    key: Secret,
    algorithm: hmac::Algorithm,
    digits: u32,
    period: u64,
}

/// Wipes the expanded `ring::hmac::Key` schedule via `write_volatile(0)` when leaving `code()`.
struct HmacKeyGuard(MaybeUninit<hmac::Key>);

impl HmacKeyGuard {
    fn new(algorithm: hmac::Algorithm, secret: &[u8]) -> Self {
        Self(MaybeUninit::new(hmac::Key::new(algorithm, secret)))
    }

    fn key(&self) -> &hmac::Key {
        unsafe { self.0.assume_init_ref() }
    }
}

impl Drop for HmacKeyGuard {
    fn drop(&mut self) {
        unsafe {
            self.0.assume_init_drop();
            let ptr = self.0.as_mut_ptr().cast::<u8>();
            for offset in 0..size_of::<hmac::Key>() {
                ptr.add(offset).write_volatile(0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Wipes transient Base32 bit-accumulator registers on any return path.
struct PendingBitsGuard(u16);

impl Drop for PendingBitsGuard {
    fn drop(&mut self) {
        unsafe {
            std::ptr::write_volatile(&mut self.0, 0);
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

pub(super) fn validate(raw: &[u8]) -> Result<(), String> {
    parse(raw).map(drop).ok_or_else(|| INVALID.into())
}

fn extract_dynamic_code(digest: &[u8], digits: u32) -> Result<String, String> {
    let last_byte = *digest.last().ok_or(INVALID)?;
    let offset = usize::from(last_byte & 0x0f);
    let end = offset.checked_add(4).ok_or(INVALID)?;
    let window = digest.get(offset..end).ok_or(INVALID)?;
    let bytes: [u8; 4] = window.try_into().map_err(|_| INVALID)?;
    let modulus = 10u32.checked_pow(digits).ok_or(INVALID)?;
    let value = (u32::from_be_bytes(bytes) & 0x7fff_ffff) % modulus;
    Ok(format!("{value:0width$}", width = digits as usize))
}

pub(super) fn code(raw: &[u8], unix_seconds: u64) -> Result<(String, u64), String> {
    let setup = parse(raw).ok_or(INVALID)?;
    let counter = unix_seconds / setup.period;
    let expires = unix_seconds
        .checked_add(setup.period - unix_seconds % setup.period)
        .ok_or("인증 코드의 만료 시간을 계산할 수 없습니다.")?;
    let key_guard = HmacKeyGuard::new(setup.algorithm, &setup.key.0);
    let mut counter_bytes = counter.to_be_bytes();
    let tag = hmac::sign(key_guard.key(), &counter_bytes);
    super::wipe(&mut counter_bytes);
    // RFC 4226 dynamic truncation without panic-prone indexing or unwrap().
    let formatted = extract_dynamic_code(tag.as_ref(), setup.digits)?;
    Ok((formatted, expires))
}

fn parse(raw: &[u8]) -> Option<Setup> {
    if raw.len() > MAX_VALUE_BYTES || !raw.len().is_multiple_of(2) {
        return None;
    }
    let units = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]));
    // Allocate once so the original and decoded key buffers are both wiped on drop.
    let mut text = Secret(Vec::with_capacity(raw.len() / 2 * 3));
    for scalar in char::decode_utf16(units) {
        let mut bytes = [0; 4];
        text.0
            .extend_from_slice(scalar.ok()?.encode_utf8(&mut bytes).as_bytes());
        super::wipe(&mut bytes);
    }
    let input = std::str::from_utf8(&text.0).ok()?.trim();
    if input
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("otpauth:"))
    {
        return parse_uri(input);
    }
    Some(Setup {
        key: parse_key(input.len(), input.bytes())?,
        algorithm: hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        digits: 6,
        period: DEFAULT_PERIOD,
    })
}

fn parse_uri(input: &str) -> Option<Setup> {
    if input.contains('#') || input.chars().any(char::is_control) {
        return None;
    }
    let bytes = input.as_bytes();
    if bytes.iter().enumerate().any(|(index, byte)| {
        *byte == b'%'
            && !bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    }) {
        return None;
    }

    // Parse only the URI header with Url so it never creates a second copy of the query secret.
    let (header, query) = input.split_once('?')?;
    let (scheme, rest) = header.split_once("://")?;
    let (authority, _) = rest.split_once('/')?;
    if !scheme.eq_ignore_ascii_case("otpauth") || !authority.eq_ignore_ascii_case("totp") {
        return None;
    }
    let uri = url::Url::parse(header).ok()?;
    let label = percent_decode_str(uri.path().strip_prefix('/')?)
        .decode_utf8()
        .ok()?;
    if label.trim().is_empty() || label.chars().any(char::is_control) {
        return None;
    }

    let mut fields = BTreeMap::new();
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=')?;
        let name = percent_decode_str(name)
            .decode_utf8()
            .ok()?
            .to_ascii_lowercase();
        if name.is_empty()
            || name.chars().any(char::is_control)
            || fields.insert(name, value).is_some()
        {
            return None;
        }
    }
    // The counter and nonstandard encoders imply a different code generator.
    if fields.contains_key("counter") || fields.contains_key("encoder") {
        return None;
    }

    let secret = fields.get("secret")?;
    let algorithm = match fields.get("algorithm") {
        None => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        Some(raw) => match percent_decode_str(raw)
            .decode_utf8()
            .ok()?
            .to_ascii_uppercase()
            .as_str()
        {
            "SHA1" => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            "SHA256" => hmac::HMAC_SHA256,
            "SHA512" => hmac::HMAC_SHA512,
            _ => return None,
        },
    };
    let digits = match fields.get("digits") {
        None => 6,
        Some(raw) => match percent_decode_str(raw).decode_utf8().ok()?.as_ref() {
            "6" => 6,
            "8" => 8,
            _ => return None,
        },
    };
    let period = match fields.get("period") {
        None => DEFAULT_PERIOD,
        Some(raw) => {
            let value = percent_decode_str(raw).decode_utf8().ok()?;
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            value.parse().ok()?
        }
    };
    if !(1..=MAX_PERIOD).contains(&period) {
        return None;
    }
    Some(Setup {
        key: parse_key(secret.len(), percent_decode_str(secret))?,
        algorithm,
        digits,
        period,
    })
}

fn parse_key(input_len: usize, input: impl Iterator<Item = u8>) -> Option<Secret> {
    let mut key = Secret(Vec::with_capacity(input_len * 5 / 8));
    let mut pending = PendingBitsGuard(0);
    let mut bits = 0;
    let mut symbols = 0;
    let mut padding = 0;
    for unit in input.filter(|byte| !byte.is_ascii_whitespace()) {
        if unit == b'=' {
            padding += 1;
            continue;
        }
        if padding != 0 {
            return None;
        }
        let value = match unit.to_ascii_uppercase() {
            letter @ b'A'..=b'Z' => letter - b'A',
            digit @ b'2'..=b'7' => digit - b'2' + 26,
            _ => return None,
        };
        symbols += 1;
        pending.0 = (pending.0 << 5) | u16::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            key.0.push((pending.0 >> bits) as u8);
            pending.0 &= (1 << bits) - 1;
        }
    }
    let remainder = symbols % 8;
    if key.0.is_empty()
        || pending.0 != 0
        || !matches!(remainder, 0 | 2 | 4 | 5 | 7)
        || (padding != 0 && (remainder == 0 || padding != 8 - remainder))
    {
        return None;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA1_KEY: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    const SHA256_KEY: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZA";
    const SHA512_KEY: &str = concat!(
        "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
        "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNA"
    );

    fn native(input: &str) -> Vec<u8> {
        input.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn rfc6238_appendix_b_vectors() {
        let vectors = [
            (59, ["94287082", "46119246", "90693936"]),
            (1_111_111_109, ["07081804", "68084774", "25091201"]),
            (1_111_111_111, ["14050471", "67062674", "99943326"]),
            (1_234_567_890, ["89005924", "91819424", "93441116"]),
            (2_000_000_000, ["69279037", "90698825", "38618901"]),
            (20_000_000_000, ["65353130", "77737706", "47863826"]),
        ];
        let settings = [
            ("SHA1", SHA1_KEY),
            ("SHA256", SHA256_KEY),
            ("SHA512", SHA512_KEY),
        ];
        for (timestamp, expected) in vectors {
            for ((algorithm, key), expected) in settings.into_iter().zip(expected) {
                let setup = native(&format!(
                    "otpauth://totp/Test:account?secret={key}&algorithm={algorithm}&digits=8"
                ));
                assert_eq!(
                    code(&setup, timestamp).unwrap(),
                    (expected.into(), (timestamp / 30 + 1) * 30)
                );
            }
        }
    }

    #[test]
    fn raw_key_defaults_and_expiration() {
        let key = native(" gezdgnbv gy3tqojq gezdgnbv gy3tqojq ");
        assert_eq!(code(&key, 30).unwrap(), ("287082".into(), 60));
        assert_eq!(code(&key, 59).unwrap(), ("287082".into(), 60));
        assert_eq!(code(&key, 60).unwrap(), ("359152".into(), 90));
        assert_eq!(code(&key, 1_111_111_109).unwrap().0, "081804");
        assert!(code(&key, u64::MAX).is_err());
    }

    #[test]
    fn enrollment_accepts_encoded_fields_padding_and_custom_period() {
        let setup = native(&format!(
            "OTPAUTH://TOTP/%ED%86%A0%ED%81%B0%3Auser?s%65cret={SHA256_KEY}%3D%3D%3D%3D&algorithm=sha256&digits=%38&period=%36%30"
        ));
        assert_eq!(code(&setup, 119).unwrap(), ("46119246".into(), 120));
        assert_eq!(code(&setup, 120).unwrap().1, 180);
        assert!(validate(&native("m y === ===")).is_ok());
    }

    #[test]
    fn rejects_invalid_input_without_including_it_in_errors() {
        for bad in [
            "A",
            "MZ",
            "MZX",
            "MY===",
            "M=Y=====",
            "M0",
            "MY========",
            "MY\0",
            "otpauth://hotp/user?secret=MY&counter=0",
            "otpauth://totp/user?secret=MY&counter=0",
            "otpauth://totp/user?secret=MY&encoder=steam",
            "otpauth://totp/?secret=MY",
            "otpauth://totp/user?issuer=Test",
            "otpauth://totp/user?secret=%FF",
            "otpauth://totp/user?secret=MY%",
            "otpauth://totp/user?secret=MY&%53ecret=MY",
            "otpauth://totp/user?secret=MY&algorithm=MD5",
            "otpauth://totp/user?secret=MY&digits=7",
            "otpauth://totp/user?secret=MY&digits=6&digits=8",
            "otpauth://totp/user?secret=MY&period=0",
            "otpauth://totp/user?secret=MY&period=301",
            "otpauth://totp/user?secret=MY&period=30&period=30",
            "otpauth://totp/user?secret=MY#fragment",
            "otpauth://user@totp/user?secret=MY",
        ] {
            assert_eq!(validate(&native(bad)).unwrap_err(), INVALID);
        }
        assert!(validate(b"A").is_err());
        assert!(validate(&[0, 0xd8]).is_err());
    }

    #[test]
    fn dynamic_truncation_never_panics_on_short_or_out_of_bounds_digests() {
        assert!(extract_dynamic_code(&[], 6).is_err());
        assert!(extract_dynamic_code(&[0x00, 0x01, 0x02], 6).is_err());
        // Last byte low nibble = 0x0f (offset 15), total len = 18 -> 15..19 out of bounds
        assert!(extract_dynamic_code(&[0x0f; 18], 6).is_err());
        // Valid 20-byte SHA-1 length with max offset 15 (15..19 in bounds)
        let mut valid = [0u8; 20];
        valid[19] = 0x0f;
        assert_eq!(extract_dynamic_code(&valid, 6).unwrap(), "000000");
    }
}
