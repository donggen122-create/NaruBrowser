//! The text encoding of a fetched page (docs/CEF_R12_TOOLS.md, 2.2): the
//! `charset` of the `Content-Type`, then a byte order mark, then the
//! `<meta>` in the first 1,024 bytes of HTML, then UTF-8. Anything but
//! UTF-8 and UTF-16 is decoded by Windows through its code pages, so no
//! table of characters is carried here. A name that is not known is read as
//! UTF-8, and what does not decode becomes the replacement character.

/// How the bytes of a page are turned into text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// A Windows code page.
    CodePage(u32),
}

/// How far into HTML a `<meta>` that names the encoding is looked for.
const META_WINDOW: usize = 1_024;

/// The encoding a label names (the part after `charset=`), if it is one
/// this module knows.
pub fn encoding_of_label(label: &str) -> Option<Encoding> {
    let label = label
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();
    Some(match label.as_str() {
        "utf-8" | "utf8" | "unicode-1-1-utf-8" | "x-unicode20utf8" => Encoding::Utf8,
        "utf-16" | "utf-16le" | "ucs-2" | "unicode" | "csunicode" => Encoding::Utf16Le,
        "utf-16be" => Encoding::Utf16Be,
        // The Windows code page 949 reads EUC-KR and its extension.
        "euc-kr" | "ks_c_5601-1987" | "ks_c_5601" | "ks_c_5601-1989" | "cp949" | "ms949"
        | "uhc" | "korean" | "x-windows-949" | "windows-949" | "iso-ir-149" | "csksc56011987" => {
            Encoding::CodePage(949)
        }
        "shift_jis" | "shift-jis" | "sjis" | "x-sjis" | "ms_kanji" | "csshiftjis"
        | "windows-31j" | "ms932" | "cp932" | "x-ms-cp932" => Encoding::CodePage(932),
        "euc-jp" | "x-euc-jp" | "cseucpkdfmtjapanese" => Encoding::CodePage(51932),
        "iso-2022-jp" | "csiso2022jp" => Encoding::CodePage(50220),
        "gbk" | "gb2312" | "gb_2312" | "gb_2312-80" | "x-gbk" | "cp936" | "ms936" | "chinese"
        | "csgb2312" | "iso-ir-58" => Encoding::CodePage(936),
        "gb18030" => Encoding::CodePage(54936),
        "big5" | "big5-hkscs" | "x-x-big5" | "cn-big5" | "csbig5" | "big-5" => {
            Encoding::CodePage(950)
        }
        "iso-8859-1" | "iso8859-1" | "latin1" | "l1" | "ibm819" | "cp819" | "windows-1252"
        | "cp1252" | "x-cp1252" | "us-ascii" | "ascii" | "iso_8859-1" => Encoding::CodePage(1252),
        // As the web does, `iso-8859-9` is Windows-1254 and `iso-8859-11`
        // is Windows-874.
        "iso-8859-9" | "latin5" | "windows-1254" | "cp1254" => Encoding::CodePage(1254),
        "iso-8859-11" | "tis-620" | "windows-874" | "cp874" => Encoding::CodePage(874),
        "iso-8859-2" | "latin2" | "l2" => Encoding::CodePage(28592),
        "iso-8859-3" => Encoding::CodePage(28593),
        "iso-8859-4" => Encoding::CodePage(28594),
        "iso-8859-5" | "cyrillic" => Encoding::CodePage(28595),
        "iso-8859-6" | "arabic" => Encoding::CodePage(28596),
        "iso-8859-7" | "greek" => Encoding::CodePage(28597),
        "iso-8859-8" | "hebrew" => Encoding::CodePage(28598),
        "iso-8859-13" => Encoding::CodePage(28603),
        "iso-8859-15" | "latin9" | "l9" => Encoding::CodePage(28605),
        "windows-1250" | "cp1250" | "x-cp1250" => Encoding::CodePage(1250),
        "windows-1251" | "cp1251" | "x-cp1251" => Encoding::CodePage(1251),
        "windows-1253" | "cp1253" => Encoding::CodePage(1253),
        "windows-1255" | "cp1255" => Encoding::CodePage(1255),
        "windows-1256" | "cp1256" => Encoding::CodePage(1256),
        "windows-1257" | "cp1257" => Encoding::CodePage(1257),
        "windows-1258" | "cp1258" => Encoding::CodePage(1258),
        "koi8-r" | "koi8" | "koi8_r" | "cskoi8r" => Encoding::CodePage(20866),
        "koi8-u" => Encoding::CodePage(21866),
        "macintosh" | "mac" | "x-mac-roman" => Encoding::CodePage(10000),
        _ => return None,
    })
}

/// The `charset` parameter of a `Content-Type` value.
pub fn charset_of_content_type(value: &str) -> Option<String> {
    for parameter in value.split(';').skip(1) {
        let (name, content) = parameter.split_once('=')?;
        if name.trim().eq_ignore_ascii_case("charset") {
            let content = content
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            return (!content.is_empty()).then(|| content.to_owned());
        }
    }
    None
}

/// The encoding a byte order mark announces, and how long the mark is.
pub fn bom(bytes: &[u8]) -> Option<(Encoding, usize)> {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        Some((Encoding::Utf8, 3))
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        Some((Encoding::Utf16Le, 2))
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        Some((Encoding::Utf16Be, 2))
    } else {
        None
    }
}

/// The label of a `<meta charset=...>` or a `<meta http-equiv content=...;
/// charset=...>` among the first bytes of an HTML page.
pub fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(META_WINDOW)];
    let lower = head.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = find(&lower[from..], b"<meta") {
        let start = from + found + 5;
        let end = lower[start..]
            .iter()
            .position(|&b| b == b'>')
            .map_or(lower.len(), |at| start + at);
        let tag = &lower[start..end];
        if let Some(at) = find(tag, b"charset") {
            let mut rest = &tag[at + 7..];
            while rest.first().is_some_and(|b| b.is_ascii_whitespace()) {
                rest = &rest[1..];
            }
            if rest.first() == Some(&b'=') {
                rest = &rest[1..];
                while rest.first().is_some_and(|b| b.is_ascii_whitespace()) {
                    rest = &rest[1..];
                }
                if matches!(rest.first(), Some(b'"') | Some(b'\'')) {
                    rest = &rest[1..];
                }
                let label: String = rest
                    .iter()
                    .take_while(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
                    })
                    .map(|&b| b as char)
                    .collect();
                if !label.is_empty() {
                    return Some(label);
                }
            }
        }
        from = end.min(lower.len());
        if from >= lower.len() {
            break;
        }
    }
    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The text of `bytes`. `header` is the `charset` of the `Content-Type`;
/// `is_html` allows the `<meta>` to be looked at. Returns the text and the
/// encoding that was used.
pub fn decode(bytes: &[u8], header: Option<&str>, is_html: bool) -> (String, Encoding) {
    let mark = bom(bytes);
    let encoding = header
        .and_then(encoding_of_label)
        .or(mark.map(|(encoding, _)| encoding))
        .or_else(|| {
            if is_html {
                meta_charset(bytes).and_then(|label| encoding_of_label(&label))
            } else {
                None
            }
        })
        .unwrap_or(Encoding::Utf8);
    // The mark is not text, whichever encoding named it.
    let body = match mark {
        Some((marked, length)) if marked == encoding => &bytes[length..],
        _ => bytes,
    };
    (decode_with(body, encoding), encoding)
}

fn decode_with(bytes: &[u8], encoding: Encoding) -> String {
    match encoding {
        Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Encoding::Utf16Le => utf16(bytes, u16::from_le_bytes),
        Encoding::Utf16Be => utf16(bytes, u16::from_be_bytes),
        Encoding::CodePage(page) => {
            code_page(bytes, page).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| unit(*pair)).collect();
    String::from_utf16_lossy(&units)
}

/// Windows turns the bytes into UTF-16. `None` when it cannot (a code page
/// this machine does not have).
#[cfg(windows)]
fn code_page(bytes: &[u8], page: u32) -> Option<String> {
    use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    if bytes.is_empty() {
        return Some(String::new());
    }
    if bytes.len() > i32::MAX as usize {
        return None;
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: both calls get slices that live for the call; the second
    // writes only as many units as the first said.
    unsafe {
        let needed = MultiByteToWideChar(page, flags, bytes, None);
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(page, flags, bytes, Some(&mut wide));
        if written <= 0 {
            return None;
        }
        wide.truncate(written as usize);
        Some(String::from_utf16_lossy(&wide))
    }
}

#[cfg(not(windows))]
fn code_page(_bytes: &[u8], _page: u32) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // "한글 테스트" in EUC-KR.
    const EUC_KR: [u8; 11] = [
        0xc7, 0xd1, 0xb1, 0xdb, 0x20, 0xc5, 0xd7, 0xbd, 0xba, 0xc6, 0xae,
    ];

    #[test]
    fn labels_of_the_common_encodings_are_known() {
        assert_eq!(encoding_of_label("UTF-8"), Some(Encoding::Utf8));
        assert_eq!(
            encoding_of_label(" \"euc-kr\" "),
            Some(Encoding::CodePage(949))
        );
        assert_eq!(
            encoding_of_label("ks_c_5601-1987"),
            Some(Encoding::CodePage(949))
        );
        assert_eq!(encoding_of_label("CP949"), Some(Encoding::CodePage(949)));
        assert_eq!(
            encoding_of_label("Shift_JIS"),
            Some(Encoding::CodePage(932))
        );
        assert_eq!(encoding_of_label("gb2312"), Some(Encoding::CodePage(936)));
        assert_eq!(encoding_of_label("GBK"), Some(Encoding::CodePage(936)));
        assert_eq!(encoding_of_label("big5"), Some(Encoding::CodePage(950)));
        assert_eq!(
            encoding_of_label("iso-8859-1"),
            Some(Encoding::CodePage(1252))
        );
        assert_eq!(
            encoding_of_label("windows-1252"),
            Some(Encoding::CodePage(1252))
        );
        assert_eq!(encoding_of_label("koi8-r"), Some(Encoding::CodePage(20866)));
        assert_eq!(encoding_of_label("x-unknown"), None);
        assert_eq!(encoding_of_label(""), None);
    }

    #[test]
    fn the_charset_of_a_content_type_is_found_with_any_quoting() {
        let of = |value| charset_of_content_type(value);
        assert_eq!(of("text/html; charset=EUC-KR").as_deref(), Some("EUC-KR"));
        assert_eq!(of("text/html;charset=\"utf-8\"").as_deref(), Some("utf-8"));
        assert_eq!(
            of("text/html; foo=bar; Charset = 'gbk' ").as_deref(),
            Some("gbk")
        );
        assert_eq!(of("text/html"), None);
        assert_eq!(of("text/html; charset="), None);
    }

    #[test]
    fn a_meta_in_the_first_kilobyte_names_the_encoding() {
        let page = b"<html><head><META CHARSET=\"EUC-KR\"></head>";
        assert_eq!(meta_charset(page).as_deref(), Some("euc-kr"));
        let old = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=ks_c_5601-1987\">";
        assert_eq!(meta_charset(old).as_deref(), Some("ks_c_5601-1987"));
        assert_eq!(
            meta_charset(b"<meta name=\"viewport\" content=\"x\">"),
            None
        );
        // Past the first 1,024 bytes it is not looked at.
        let mut late = vec![b' '; 2_000];
        late.extend_from_slice(b"<meta charset=gbk>");
        assert_eq!(meta_charset(&late), None);
        assert_eq!(meta_charset(b""), None);
        assert_eq!(meta_charset(b"<meta"), None);
        assert_eq!(meta_charset(b"<meta charset"), None);
    }

    #[test]
    fn the_order_is_header_then_bom_then_meta_then_utf8() {
        let (text, used) = decode("가나".as_bytes(), None, true);
        assert_eq!((text.as_str(), used), ("가나", Encoding::Utf8));
        let mut bom_text = vec![0xef, 0xbb, 0xbf];
        bom_text.extend_from_slice("가나".as_bytes());
        assert_eq!(decode(&bom_text, None, false).0, "가나");
        let utf16: Vec<u8> = std::iter::once(0xfeff_u16)
            .chain("가a".encode_utf16())
            .flat_map(u16::to_be_bytes)
            .collect();
        assert_eq!(
            decode(&utf16, None, false),
            ("가a".to_owned(), Encoding::Utf16Be)
        );
        // The header wins over the meta and over the mark.
        let page = b"<meta charset=iso-8859-1>\xc3\xa9";
        assert_eq!(
            decode(page, Some("utf-8"), true).0,
            "<meta charset=iso-8859-1>é"
        );
        // An unknown name is UTF-8 with the replacement character.
        let (text, used) = decode(b"a\xffb", Some("x-nonsense"), true);
        assert_eq!((text.as_str(), used), ("a\u{fffd}b", Encoding::Utf8));
    }

    #[cfg(windows)]
    #[test]
    fn windows_code_pages_decode_korean_japanese_chinese_and_latin() {
        assert_eq!(decode(&EUC_KR, Some("euc-kr"), false).0, "한글 테스트");
        assert_eq!(
            decode(&EUC_KR, Some("ks_c_5601-1987"), false).0,
            "한글 테스트"
        );
        let mut page = b"<html><meta charset=euc-kr><body>".to_vec();
        page.extend_from_slice(&EUC_KR);
        assert!(decode(&page, None, true).0.ends_with("한글 테스트"));
        // The same page without a name for HTML-less text is not decoded.
        assert!(!decode(&page, None, false).0.contains("한글"));
        // "日本語" in Shift_JIS, "中文" in GBK, "中文" in Big5, "é" in Latin-1.
        assert_eq!(
            decode(
                &[0x93, 0xfa, 0x96, 0x7b, 0x8c, 0xea],
                Some("shift_jis"),
                false
            )
            .0,
            "日本語"
        );
        assert_eq!(
            decode(&[0xd6, 0xd0, 0xce, 0xc4], Some("gbk"), false).0,
            "中文"
        );
        assert_eq!(
            decode(&[0xa4, 0xa4, 0xa4, 0xe5], Some("big5"), false).0,
            "中文"
        );
        assert_eq!(
            decode(&[0x63, 0x61, 0x66, 0xe9], Some("iso-8859-1"), false).0,
            "café"
        );
        // Bytes that are not valid in the code page do not stop the decoding.
        let (text, _) = decode(&[0xc7, 0xd1, 0xff, 0xff, 0x41], Some("euc-kr"), false);
        assert!(text.starts_with('한') && text.ends_with('A'));
    }
}
