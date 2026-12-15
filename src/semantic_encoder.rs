use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

const MAGIC: &[u8; 8] = b"NARUVEC1";
const DIMENSIONS: usize = 128;
const MAX_ROWS: usize = 150_000;
const MAX_MODEL_BYTES: usize = 32 * 1024 * 1024;
const MAX_WORD_CHARS: usize = 100;
const MAX_TOKEN_BYTES: usize = 4 * MAX_WORD_CHARS + 2;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_PIECES: usize = 512;
const SPECIAL_TOKENS: [&str; 5] = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "[MASK]"];

struct Row {
    scale: f32,
    weights: [u8; DIMENSIONS],
}

pub(crate) struct Encoder {
    vocabulary: HashMap<Box<str>, usize>,
    rows: Vec<Row>,
    unknown: usize,
}

impl Encoder {
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        file.take((MAX_MODEL_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        Self::decode(&bytes).map_err(str::to_owned)
    }

    fn decode(mut bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_MODEL_BYTES {
            return Err("semantic model exceeds the file size limit");
        }
        if &take_array::<8>(&mut bytes)? != MAGIC {
            return Err("invalid semantic model signature");
        }
        let count = u32::from_le_bytes(take_array(&mut bytes)?) as usize;
        let dimensions = u32::from_le_bytes(take_array(&mut bytes)?) as usize;
        if dimensions != DIMENSIONS {
            return Err("invalid semantic model dimension");
        }
        if count == 0 || count > MAX_ROWS || count > bytes.len() / (2 + 1 + 4 + DIMENSIONS) {
            return Err("invalid semantic model row count");
        }

        let mut vocabulary = HashMap::with_capacity(count);
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let token_length = u16::from_le_bytes(take_array(&mut bytes)?) as usize;
            if token_length == 0 || token_length > MAX_TOKEN_BYTES {
                return Err("invalid semantic model token length");
            }
            let (token, remaining) = bytes
                .split_at_checked(token_length)
                .ok_or("truncated semantic model token")?;
            let token = std::str::from_utf8(token).map_err(|_| "invalid semantic model UTF-8")?;
            bytes = remaining;
            let scale = f32::from_le_bytes(take_array(&mut bytes)?);
            if !scale.is_finite() || !(0.0..=f32::MAX / 128.0).contains(&scale) {
                return Err("invalid semantic model scale");
            }
            let weights = take_array(&mut bytes)?;
            if vocabulary.insert(Box::<str>::from(token), index).is_some() {
                return Err("duplicate semantic model token");
            }
            rows.push(Row { scale, weights });
        }
        if !bytes.is_empty() {
            return Err("trailing data in semantic model");
        }
        let unknown = *vocabulary
            .get("[UNK]")
            .ok_or("missing semantic model unknown token")?;
        Ok(Self {
            vocabulary,
            rows,
            unknown,
        })
    }

    pub fn encode(&self, text: &str) -> Option<Vec<f32>> {
        let pieces = self.tokenize(text);
        if pieces.iter().all(|&piece| piece == self.unknown) {
            return None;
        }

        // Dividing the sum by its token count would cancel out during L2 normalization.
        let mut sum = [0.0f64; DIMENSIONS];
        for piece in pieces {
            let row = &self.rows[piece];
            for (component, &weight) in sum.iter_mut().zip(&row.weights) {
                *component += f64::from(weight as i8) * f64::from(row.scale);
            }
        }
        let norm = sum
            .iter()
            .map(|component| component * component)
            .sum::<f64>()
            .sqrt();
        if norm == 0.0 {
            return None;
        }
        Some(
            sum.iter()
                .map(|component| (component / norm) as f32)
                .collect(),
        )
    }

    fn tokenize(&self, text: &str) -> Vec<usize> {
        let mut end = text.len().min(MAX_TEXT_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let text = &text[..end];
        let mut pieces = Vec::new();
        let mut segment = 0;
        // The tokenizer recognizes these literals before applying BERT normalization.
        for (position, _) in text.match_indices('[') {
            let Some(token) = SPECIAL_TOKENS
                .into_iter()
                .find(|token| text[position..].starts_with(token))
            else {
                continue;
            };
            let Some(&id) = self.vocabulary.get(token) else {
                continue;
            };
            self.append_text_pieces(&text[segment..position], &mut pieces);
            if pieces.len() >= MAX_PIECES {
                break;
            }
            pieces.push(id);
            segment = position + token.len();
        }
        if pieces.len() < MAX_PIECES {
            self.append_text_pieces(&text[segment..], &mut pieces);
        }
        pieces.truncate(MAX_PIECES);
        pieces
    }

    fn append_text_pieces(&self, text: &str, pieces: &mut Vec<usize>) {
        let text = normalize(text);
        let mut start = 0;
        for (position, ch) in text.char_indices() {
            let punctuation = is_punctuation(ch);
            if !ch.is_whitespace() && !punctuation {
                continue;
            }
            if start < position {
                self.append_word_pieces(&text[start..position], pieces);
            }
            start = position + ch.len_utf8();
            if punctuation && pieces.len() < MAX_PIECES {
                self.append_word_pieces(&text[position..start], pieces);
            }
            if pieces.len() >= MAX_PIECES {
                break;
            }
        }
        if pieces.len() < MAX_PIECES && start < text.len() {
            self.append_word_pieces(&text[start..], pieces);
        }
    }

    fn append_word_pieces(&self, word: &str, pieces: &mut Vec<usize>) {
        if let Some(&id) = self.vocabulary.get(word) {
            // Any token at most 100 bytes also fits within 100 Unicode scalar values.
            if word.len() <= MAX_WORD_CHARS || word.chars().count() <= MAX_WORD_CHARS {
                pieces.push(id);
                return;
            }
        }
        let mut boundaries = [0; MAX_WORD_CHARS + 1];
        let mut length = 0;
        for (offset, ch) in word.char_indices() {
            if length == MAX_WORD_CHARS {
                pieces.push(self.unknown);
                return;
            }
            length += 1;
            boundaries[length] = offset + ch.len_utf8();
        }

        let initial_count = pieces.len();
        let mut start = 0;
        let mut continuation = String::with_capacity(word.len() + 2);
        while start < length {
            let mut next = None;
            for end in (start + 1..=length).rev() {
                let part = &word[boundaries[start]..boundaries[end]];
                let candidate = if start == 0 {
                    part
                } else {
                    continuation.clear();
                    continuation.push_str("##");
                    continuation.push_str(part);
                    &continuation
                };
                if let Some(&id) = self.vocabulary.get(candidate) {
                    next = Some((end, id));
                    break;
                }
            }
            let Some((end, id)) = next else {
                // A word that cannot be fully segmented produces one unknown token.
                pieces.truncate(initial_count);
                pieces.push(self.unknown);
                return;
            };
            start = end;
            pieces.push(id);
        }
    }
}

fn take_array<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N], &'static str> {
    let (array, remaining) = bytes
        .split_first_chunk()
        .ok_or("truncated semantic model")?;
    *bytes = remaining;
    Ok(*array)
}

fn normalize(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r')
            || ch.general_category() == GeneralCategory::SpaceSeparator
        {
            clean.push(' ');
        } else if ch == '\u{fffd}' || ch.general_category_group() == GeneralCategoryGroup::Other {
            continue;
        } else if is_chinese_character(ch) {
            clean.push(' ');
            clean.push(ch);
            clean.push(' ');
        } else {
            clean.push(ch);
        }
    }
    clean
        .chars()
        .flat_map(char::to_lowercase)
        .nfd()
        .filter(|ch| ch.general_category() != GeneralCategory::NonspacingMark)
        .collect()
}

fn is_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation() || ch.general_category_group() == GeneralCategoryGroup::Punctuation
}

fn is_chinese_character(ch: char) -> bool {
    matches!(ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0x2A700..=0x2B73F |
        0x2B740..=0x2B81F | 0x2B820..=0x2CEAF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(tokens: &[(&str, f32, [i8; 2])]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&(tokens.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(DIMENSIONS as u32).to_le_bytes());
        for &(token, scale, weights) in tokens {
            bytes.extend_from_slice(&(token.len() as u16).to_le_bytes());
            bytes.extend_from_slice(token.as_bytes());
            bytes.extend_from_slice(&scale.to_le_bytes());
            bytes.extend(weights.map(|weight| weight as u8));
            bytes.resize(bytes.len() + DIMENSIONS - weights.len(), 0);
        }
        bytes
    }

    #[test]
    fn normalizes_english_korean_and_chinese_then_finds_longest_wordpieces() {
        let bytes = model(&[
            ("[UNK]", 1.0, [1, 0]),
            ("cafe", 1.0, [1, 0]),
            ("ca", 1.0, [1, 0]),
            ("##s", 1.0, [1, 0]),
            ("서", 1.0, [1, 0]),
            ("##울", 1.0, [1, 0]),
            ("。", 1.0, [1, 0]),
            ("京", 1.0, [1, 0]),
            ("!", 1.0, [1, 0]),
        ]);
        let encoder = Encoder::decode(&bytes).unwrap();
        assert_eq!(
            encoder.tokenize("Caf\u{feff}ÉS\t서울。京!"),
            [1, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(encoder.tokenize("CafeZ"), [0]);
        assert_eq!(encoder.tokenize("Cafe[UNK]서울"), [1, 0, 4, 5]);
    }

    #[test]
    fn dequantizes_signed_components_and_normalizes_the_sentence() {
        let bytes = model(&[("[UNK]", 1.0, [0, 4]), ("known", 1.5, [-2, 0])]);
        let encoder = Encoder::decode(&bytes).unwrap();
        assert!(encoder.encode("missing").is_none());
        assert!(encoder.encode(" \u{ffff} ").is_none());
        let vector = encoder.encode("known missing").unwrap();
        assert_eq!(vector.len(), DIMENSIONS);
        assert!((vector[0] + 0.6).abs() < 1.0e-6);
        assert!((vector[1] - 0.8).abs() < 1.0e-6);
        assert!(vector[2..].iter().all(|&component| component == 0.0));
    }

    #[test]
    fn bounds_words_text_and_output_pieces() {
        let bytes = model(&[
            ("[UNK]", 1.0, [0, 4]),
            ("a", 1.0, [1, 0]),
            ("##a", 1.0, [1, 0]),
        ]);
        let encoder = Encoder::decode(&bytes).unwrap();
        assert_eq!(
            encoder.tokenize(&"a".repeat(MAX_WORD_CHARS)).len(),
            MAX_WORD_CHARS
        );
        assert_eq!(encoder.tokenize(&"a".repeat(MAX_WORD_CHARS + 1)), [0]);
        assert_eq!(
            encoder.tokenize(&"a ".repeat(MAX_PIECES + 1)).len(),
            MAX_PIECES
        );
        let cut = format!("{}서울 a", " ".repeat(MAX_TEXT_BYTES - 1));
        assert!(encoder.encode(&cut).is_none());
    }

    #[test]
    fn rejects_malformed_models() {
        let valid = model(&[("[UNK]", 1.0, [1, 0])]);
        assert!(Encoder::decode(&valid[..valid.len() - 1]).is_err());
        let mut extra = valid.clone();
        extra.push(0);
        assert!(Encoder::decode(&extra).is_err());
        let mut invalid_dimensions = valid.clone();
        invalid_dimensions[12] = 127;
        assert!(Encoder::decode(&invalid_dimensions).is_err());
        let mut invalid_utf8 = valid;
        invalid_utf8[18] = 255;
        assert!(Encoder::decode(&invalid_utf8).is_err());
        assert!(Encoder::decode(&model(&[("x", 1.0, [1, 0])])).is_err());
        assert!(Encoder::decode(&model(&[("[UNK]", f32::NAN, [1, 0])])).is_err());
        assert!(Encoder::decode(&model(&[("[UNK]", 1.0, [1, 0]); 2])).is_err());
    }
}
