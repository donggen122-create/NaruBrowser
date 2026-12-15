//! The folder name of a user skill, made from its name (docs/CEF_R7_SKILLS.md,
//! 4): lower case, runs of anything that is not a letter or a digit become one
//! `-`, Korean stays.

/// Longest folder name; Windows allows 255 UTF-16 units and the skill's own
/// files come below it.
pub const MAX_SLUG_CHARS: usize = 100;

/// Names Windows keeps for devices: a folder with one of them cannot be made.
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

#[derive(Debug, PartialEq, Eq)]
pub enum SlugError {
    /// Nothing is left, or `node_modules`.
    Empty,
    TooLong,
    Reserved,
}

/// Not a full NFKC: the full-width forms (U+FF01 to U+FF5E and the ideographic
/// space) become their ASCII forms, which is what matters for names typed
/// with a Korean or Japanese input method.
pub fn fold_width(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// The key two names are compared by.
pub fn name_key(name: &str) -> String {
    fold_width(name.trim()).to_lowercase()
}

pub fn slugify(name: &str) -> Result<String, SlugError> {
    let folded = fold_width(name).to_lowercase();
    let mut slug = String::new();
    let mut pending_dash = false;
    for c in folded.chars() {
        if c.is_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
        } else {
            pending_dash = true;
        }
    }
    // `node_modules` itself loses its underscore on the way, so both spellings
    // of it are refused.
    if slug.is_empty() || slug == "node-modules" {
        return Err(SlugError::Empty);
    }
    if slug.chars().count() > MAX_SLUG_CHARS {
        return Err(SlugError::TooLong);
    }
    if RESERVED.contains(&slug.as_str()) {
        return Err(SlugError::Reserved);
    }
    Ok(slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_slugs() {
        assert_eq!(
            slugify("Weekly Metrics Review").unwrap(),
            "weekly-metrics-review"
        );
        assert_eq!(slugify("  --A__b!!c--  ").unwrap(), "a-b-c");
        assert_eq!(slugify("주간 지표 검토").unwrap(), "주간-지표-검토");
        // Full-width letters, digits and the ideographic space.
        assert_eq!(slugify("ＡＢＣ　１２３").unwrap(), "abc-123");
        assert_eq!(slugify("Ｗｅｅｋｌｙ！").unwrap(), "weekly");
    }

    #[test]
    fn refuses_bad_values() {
        for empty in [
            "",
            "   ",
            "---",
            "!!!",
            "Node_Modules",
            "ＮＯＤＥ＿ＭＯＤＵＬＥＳ",
        ] {
            assert_eq!(slugify(empty), Err(SlugError::Empty), "{empty:?}");
        }
        assert_eq!(slugify("CON"), Err(SlugError::Reserved));
        assert_eq!(slugify("a".repeat(101).as_str()), Err(SlugError::TooLong));
        assert!(slugify(&"a".repeat(100)).is_ok());
    }

    #[test]
    fn keys_ignore_case_and_width() {
        assert_eq!(name_key(" ＰＤＦ Tool "), name_key("pdf tool"));
    }
}
