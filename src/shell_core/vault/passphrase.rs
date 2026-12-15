//! CSPRNG passphrase generator backed by a curated offline ASCII English wordlist
//! and unbiased rejection sampling (`ring::rand::SystemRandom`).
//!
//! All intermediate buffers and the resulting UTF-16LE `Secret` are volatile-zeroized
//! on drop (`write_volatile(0)` + `SeqCst` compiler fence) on both `Ok` and `Err` paths.

use super::{Secret, MAX_VALUE_BYTES};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

pub const MIN_WORD_COUNT: u8 = 4;
pub const MAX_WORD_COUNT: u8 = 8;
pub const DEFAULT_WORD_COUNT: u8 = 5;
pub const MIN_PASSPHRASE_CHARS: usize = 12;
const NUMBER_DIGITS: usize = 4;

/// Curated offline wordlist of 320 unique 4..=8-character lowercase ASCII English words.
/// `320 >= 256` and `65536 % 320 != 0`, ensuring unbiased rejection sampling is exercised.
pub const WORDLIST: &[&str] = &[
    "able", "acorn", "acre", "aged", "agile", "ahead", "alder", "alert",
    "align", "alloy", "almond", "aloe", "aloft", "alpha", "alpine", "amber",
    "amble", "amid", "amity", "ample", "anchor", "anew", "angle", "anise",
    "anklet", "anthem", "anvil", "apex", "apron", "arbor", "arch", "ardor",
    "arena", "argon", "arise", "armor", "aroma", "arrow", "ashen", "aspen",
    "asset", "atlas", "atom", "attic", "audio", "augur", "aurora", "autumn",
    "avail", "avert", "avian", "avoid", "await", "awake", "award", "aware",
    "awning", "axiom", "axis", "azure", "badge", "badger", "bagel", "baker",
    "balsa", "bamboo", "banjo", "banner", "banyan", "barley", "baron", "barrel",
    "basalt", "basil", "basin", "basket", "batch", "baton", "bayou", "beacon",
    "beaker", "beaver", "beech", "beetle", "belfry", "bell", "beluga", "bench",
    "berry", "berth", "beryl", "bevel", "bison", "blade", "blank", "blaze",
    "blend", "bless", "blimp", "bliss", "block", "bloom", "bluff", "board",
    "bobcat", "bodice", "boiler", "bold", "bolero", "bolt", "bonfire", "bonsai",
    "bonus", "book", "boost", "booth", "border", "botany", "bough", "bounty",
    "boxer", "brace", "braid", "brake", "branch", "brand", "brass", "brave",
    "brawl", "bread", "break", "breeze", "briar", "brick", "bridge", "bridle",
    "brief", "bright", "brim", "brine", "bring", "brink", "brisk", "broad",
    "broil", "bronze", "brooch", "brook", "broom", "broth", "brown", "brush",
    "bubble", "buck", "bucket", "buckle", "budget", "buffer", "bugle", "build",
    "bulb", "bulge", "bullet", "bumper", "bundle", "bunker", "buoy", "burrow",
    "bushel", "butter", "button", "buyer", "cabin", "cable", "cacao", "cache",
    "cactus", "cadet", "cage", "cairn", "cake", "calico", "calm", "camel",
    "cameo", "camera", "camp", "canal", "canary", "candle", "candy", "canine",
    "cannon", "canoe", "canopy", "canton", "canvas", "canyon", "cape", "caper",
    "capon", "carat", "carbon", "card", "cargo", "carib", "carob", "carol",
    "carom", "carp", "carpet", "carrot", "cart", "carton", "carve", "case",
    "cashew", "casing", "cask", "casket", "castle", "catch", "catnip", "cattle",
    "cause", "cave", "cavern", "caviar", "cedar", "celery", "cellar", "cello",
    "cement", "census", "center", "cereal", "chain", "chair", "chalet", "chalk",
    "champ", "chance", "change", "chant", "chapel", "charge", "charm", "chart",
    "chase", "chasm", "cheap", "check", "cheek", "cheer", "cheese", "chef",
    "cherry", "chess", "chest", "chime", "china", "chip", "chisel", "chive",
    "choice", "choir", "chord", "chore", "chorus", "chosen", "chrome", "chunk",
    "churn", "cider", "cigar", "cinder", "cinema", "cipher", "circle", "circus",
    "citadel", "citric", "citron", "citrus", "city", "civic", "civil", "claim",
    "clam", "clamp", "clang", "clank", "clap", "claret", "clarion", "clarity",
    "clash", "clasp", "class", "clause", "claw", "clay", "clean", "clear",
    "cleat", "cleave", "clef", "cleft", "clerk", "clever", "click", "cliff",
    "climb", "clime", "clinch", "cling", "clinic", "clink", "clip", "cloak",
];

fn default_word_count() -> u8 {
    DEFAULT_WORD_COUNT
}

fn default_separator() -> String {
    "-".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PassphraseOptions {
    #[serde(default = "default_word_count")]
    pub word_count: u8,
    #[serde(default = "default_separator")]
    pub separator: String,
    #[serde(default)]
    pub capitalize: bool,
    #[serde(default)]
    pub include_number: bool,
}

impl Default for PassphraseOptions {
    fn default() -> Self {
        Self {
            word_count: DEFAULT_WORD_COUNT,
            separator: default_separator(),
            capitalize: false,
            include_number: false,
        }
    }
}

impl PassphraseOptions {
    pub fn validate(&self) -> Result<u8, String> {
        if !(MIN_WORD_COUNT..=MAX_WORD_COUNT).contains(&self.word_count) {
            return Err(format!(
                "암호구 단어 수는 {MIN_WORD_COUNT}~{MAX_WORD_COUNT}개 사이여야 합니다."
            ));
        }
        let sep_bytes = self.separator.as_bytes();
        if sep_bytes.len() != 1 || !matches!(sep_bytes[0], b'-' | b'_' | b'.' | b' ') {
            return Err(
                "암호구 구분자는 단일 ASCII 문자('-', '_', '.', ' ')만 사용할 수 있습니다.".into(),
            );
        }
        Ok(sep_bytes[0])
    }
}

#[derive(Debug)]
pub struct GeneratedPassphrase {
    pub secret: Secret,
    pub word_count: u8,
    pub entropy_bits: u32,
}

/// Computes the cryptographic entropy (in whole bits, floored) of a generated passphrase.
/// Deterministic capitalization does not inflate claimed entropy.
pub fn compute_entropy_bits(word_count: u8, include_number: bool) -> u32 {
    let per_word = (WORDLIST.len() as f64).log2();
    let mut bits = per_word * f64::from(word_count);
    if include_number {
        bits += 10_f64.powi(NUMBER_DIGITS as i32).log2();
    }
    bits.floor().max(0.0) as u32
}

/// Unbiased CSPRNG index in `0..bound` using rejection sampling on a single byte (`bound <= 256`).
fn random_index_u8(rng: &SystemRandom, bound: usize) -> Result<usize, String> {
    if bound == 0 || bound > 256 {
        return Err("난수 범위 설정이 올바르지 않습니다.".into());
    }
    let zone = 256 - (256 % bound);
    let mut buf = Secret(vec![0u8; 32]);
    for _ in 0..64 {
        rng.fill(&mut buf.0)
            .map_err(|_| "암호학적으로 안전한 난수를 생성하지 못했습니다.".to_owned())?;
        for &byte in &buf.0 {
            let val = usize::from(byte);
            if val < zone {
                return Ok(val % bound);
            }
        }
    }
    Err("암호학적으로 안전한 난수를 생성하지 못했습니다.".into())
}

/// Unbiased CSPRNG index in `0..bound` using rejection sampling on `u16` (`bound <= 65536`).
fn random_index_u16(rng: &SystemRandom, bound: usize) -> Result<usize, String> {
    if bound == 0 || bound > 65_536 {
        return Err("난수 범위 설정이 올바르지 않습니다.".into());
    }
    let space: u32 = 65_536;
    let bound_u32 = bound as u32;
    let zone: u32 = space - (space % bound_u32);
    let mut buf = Secret(vec![0u8; 64]);
    for _ in 0..64 {
        rng.fill(&mut buf.0)
            .map_err(|_| "암호학적으로 안전한 난수를 생성하지 못했습니다.".to_owned())?;
        for pair in buf.0.as_chunks::<2>().0 {
            let val = u32::from(u16::from_le_bytes([pair[0], pair[1]]));
            if val < zone {
                return Ok((val % bound_u32) as usize);
            }
        }
    }
    Err("암호학적으로 안전한 난수를 생성하지 못했습니다.".into())
}

/// Generates a CSPRNG passphrase encoded as UTF-16LE inside a zeroizing [`Secret`].
pub fn generate_passphrase(options: &PassphraseOptions) -> Result<GeneratedPassphrase, String> {
    let sep = options.validate()?;
    let rng = SystemRandom::new();

    // Pre-reserve exact worst-case ASCII length to avoid reallocation copies of plaintext.
    let max_ascii_len = usize::from(options.word_count) * 9 + 1 + NUMBER_DIGITS;
    let mut ascii = Secret(Vec::with_capacity(max_ascii_len));

    for idx in 0..options.word_count {
        if idx > 0 {
            ascii.0.push(sep);
        }
        let word_idx = random_index_u16(&rng, WORDLIST.len())?;
        let word = WORDLIST
            .get(word_idx)
            .ok_or_else(|| "암호구 단어 선택 중 오류가 발생했습니다.".to_owned())?;
        let bytes = word.as_bytes();
        if options.capitalize {
            if let Some((&first, rest)) = bytes.split_first() {
                ascii.0.push(first.to_ascii_uppercase());
                ascii.0.extend_from_slice(rest);
            }
        } else {
            ascii.0.extend_from_slice(bytes);
        }
    }

    if options.include_number {
        ascii.0.push(sep);
        for _ in 0..NUMBER_DIGITS {
            let digit = random_index_u8(&rng, 10)? as u8;
            ascii.0.push(b'0' + digit);
        }
    }

    let char_len = ascii.0.len();
    let utf16_bytes = char_len
        .checked_mul(size_of::<u16>())
        .ok_or_else(|| "생성된 암호구 길이가 허용 범위를 넘었습니다.".to_owned())?;
    if char_len < MIN_PASSPHRASE_CHARS || utf16_bytes > MAX_VALUE_BYTES {
        return Err("생성된 암호구가 최소 길이(12자) 보안 정책을 충족하지 못했습니다.".into());
    }

    let mut utf16le = Secret(Vec::with_capacity(utf16_bytes));
    for &byte in &ascii.0 {
        utf16le.0.extend_from_slice(&u16::from(byte).to_le_bytes());
    }
    drop(ascii);

    Ok(GeneratedPassphrase {
        secret: utf16le,
        word_count: options.word_count,
        entropy_bits: compute_entropy_bits(options.word_count, options.include_number),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn decode_utf16le(secret: &Secret) -> String {
        assert!(secret.0.len().is_multiple_of(2));
        let units: Vec<u16> = secret
            .0
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn wordlist_meets_size_uniqueness_and_ascii_shape_invariants() {
        assert!(
            WORDLIST.len() >= 256,
            "wordlist must have >= 256 words, got {}",
            WORDLIST.len()
        );
        let mut seen = HashSet::with_capacity(WORDLIST.len());
        for &word in WORDLIST {
            assert!(
                (4..=8).contains(&word.len()),
                "word '{word}' length {} outside 4..=8",
                word.len()
            );
            assert!(
                word.bytes().all(|b| b.is_ascii_lowercase()),
                "word '{word}' must be lowercase ASCII"
            );
            assert!(seen.insert(word), "duplicate word in wordlist: '{word}'");
        }
    }

    #[test]
    fn generates_valid_passphrases_across_option_variants_and_rejects_invalid_options() {
        // Default options
        let default_gen = generate_passphrase(&PassphraseOptions::default()).unwrap();
        assert_eq!(default_gen.word_count, DEFAULT_WORD_COUNT);
        assert!(default_gen.entropy_bits >= 40);
        let default_text = decode_utf16le(&default_gen.secret);
        assert!(default_text.len() >= MIN_PASSPHRASE_CHARS);
        let parts: Vec<&str> = default_text.split('-').collect();
        assert_eq!(parts.len(), usize::from(DEFAULT_WORD_COUNT));
        assert!(parts.iter().all(|w| WORDLIST.contains(w)));

        // Capitalized + number + custom separators
        for sep in ["-", "_", ".", " "] {
            let opts = PassphraseOptions {
                word_count: 6,
                separator: sep.to_owned(),
                capitalize: true,
                include_number: true,
            };
            let gen = generate_passphrase(&opts).unwrap();
            assert_eq!(gen.word_count, 6);
            assert_eq!(gen.entropy_bits, compute_entropy_bits(6, true));
            let text = decode_utf16le(&gen.secret);
            assert!(text.len() >= MIN_PASSPHRASE_CHARS);
            let segs: Vec<&str> = text.split(sep).collect();
            assert_eq!(segs.len(), 7);
            for word in &segs[..6] {
                let first = word.chars().next().unwrap();
                assert!(first.is_ascii_uppercase());
                assert!(WORDLIST.contains(&word.to_ascii_lowercase().as_str()));
            }
            let digits = segs[6];
            assert_eq!(digits.len(), NUMBER_DIGITS);
            assert!(digits.bytes().all(|b| b.is_ascii_digit()));
        }

        // Debug must redact secret
        let dbg = format!("{default_gen:?}");
        assert!(dbg.contains("REDACTED"));
        assert!(!dbg.contains(&default_text));

        // Invalid word counts & separators rejected fail-closed
        for bad_count in [0, 1, 3, 9, 255] {
            assert!(generate_passphrase(&PassphraseOptions {
                word_count: bad_count,
                ..PassphraseOptions::default()
            })
            .is_err());
        }
        for bad_sep in ["", "--", "/", "\n", "\u{202E}", "한"] {
            assert!(generate_passphrase(&PassphraseOptions {
                separator: bad_sep.to_owned(),
                ..PassphraseOptions::default()
            })
            .is_err());
        }
    }

    #[test]
    fn rejection_sampling_produces_broad_unbiased_distribution_without_collisions() {
        let rng = SystemRandom::new();
        let mut digit_counts = [0usize; 10];
        for _ in 0..2_000 {
            let d = random_index_u8(&rng, 10).unwrap();
            assert!(d < 10);
            digit_counts[d] += 1;
        }
        // Every digit 0..=9 should appear reasonably close to 200 (loose 5-sigma+ sanity bound: > 100)
        for (digit, &count) in digit_counts.iter().enumerate() {
            assert!(
                count > 100,
                "digit {digit} appeared only {count} times out of 2000"
            );
        }

        // Distinct passphrases across repeated invocations
        let mut unique = HashSet::new();
        for _ in 0..32 {
            let g = generate_passphrase(&PassphraseOptions::default()).unwrap();
            assert!(unique.insert(decode_utf16le(&g.secret)));
        }
    }
}
