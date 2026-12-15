//! What one REPL run gives back to the model: the text of `console.log` and
//! the images of `display`, within the limits of the context
//! (docs/CEF_R3_REPL.md, 1; Naru runtime specification, 3.8 and 3.9).

use crate::agent_rt::tools::prefix_at_boundary;
use crate::agent_rt::transcript::ContentPart;

/// The most text of one run that goes to the model.
pub const OUTPUT_MAX_BYTES: usize = 32_768;
pub const OUTPUT_TRUNCATED: &str =
    "... [REPL output truncated for context. Save to a file if you need the full output.]";
/// The most images of one run that go to the model, and their size together.
pub const MAX_IMAGES: usize = 4;
pub const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

pub fn images_omitted(count: usize) -> String {
    format!("[{count} older or oversized image(s) omitted from model context.]")
}

pub const DISPLAY_INVALID: &str = "invalid image input: display() expects raw base64, a data URL, \
     or image bytes (jpeg, png, gif or webp).";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    /// One `console.log` call, or one line of the host.
    Text(String),
    Image {
        /// Relative to the session folder, written with `/`.
        path: String,
        mime_type: String,
        bytes: usize,
    },
}

/// The output of a run in the order it was produced.
#[derive(Default)]
pub struct Output {
    items: Vec<Item>,
}

impl Output {
    pub fn text(&mut self, piece: impl Into<String>) {
        self.items.push(Item::Text(piece.into()));
    }

    pub fn image(&mut self, path: impl Into<String>, mime_type: impl Into<String>, bytes: usize) {
        self.items.push(Item::Image {
            path: path.into(),
            mime_type: mime_type.into(),
            bytes,
        });
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The content of the tool result. Pieces of text between two images
    /// are one block, joined by line breaks. Text beyond the limit is cut
    /// off with a note; of the images the newest four that fit into the
    /// size limit together are kept and the others are counted in a note.
    pub fn into_content(self) -> Vec<ContentPart> {
        // The images that stay: from the newest back.
        let mut kept = vec![false; self.items.len()];
        let (mut count, mut size, mut omitted) = (0usize, 0usize, 0usize);
        for (index, item) in self.items.iter().enumerate().rev() {
            if let Item::Image { bytes, .. } = item {
                if count < MAX_IMAGES && size + bytes <= MAX_IMAGE_BYTES {
                    kept[index] = true;
                    count += 1;
                    size += bytes;
                } else {
                    omitted += 1;
                }
            }
        }

        let mut content = Vec::new();
        let mut block = String::new();
        let mut room = OUTPUT_MAX_BYTES;
        let mut truncated = false;
        let flush = |block: &mut String, content: &mut Vec<ContentPart>| {
            if !block.is_empty() {
                content.push(ContentPart::text(std::mem::take(block)));
            }
        };
        for (index, item) in self.items.into_iter().enumerate() {
            match item {
                Item::Text(piece) => {
                    if truncated {
                        continue;
                    }
                    let separator = usize::from(!block.is_empty());
                    if piece.len() + separator <= room {
                        if separator == 1 {
                            block.push('\n');
                        }
                        block.push_str(&piece);
                        room -= piece.len() + separator;
                    } else {
                        let head = prefix_at_boundary(&piece, room.saturating_sub(separator));
                        if separator == 1 {
                            block.push('\n');
                        }
                        block.push_str(head);
                        if !block.is_empty() {
                            block.push('\n');
                        }
                        block.push_str(OUTPUT_TRUNCATED);
                        truncated = true;
                        room = 0;
                    }
                }
                Item::Image {
                    path, mime_type, ..
                } => {
                    if kept[index] {
                        flush(&mut block, &mut content);
                        content.push(ContentPart::Image { path, mime_type });
                    }
                }
            }
        }
        if omitted > 0 {
            if !block.is_empty() {
                block.push('\n');
            }
            block.push_str(&images_omitted(omitted));
        }
        flush(&mut block, &mut content);
        content
    }
}

/// The image format the bytes begin with: `png`, `jpeg`, `gif` or `webp`.
pub fn image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// The file extension of an image format.
pub fn image_extension(format: &str) -> &'static str {
    match format {
        "jpeg" => "jpg",
        "gif" => "gif",
        "webp" => "webp",
        _ => "png",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(content: &[ContentPart]) -> Vec<String> {
        content
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => text.clone(),
                ContentPart::Image { path, .. } => format!("<{path}>"),
            })
            .collect()
    }

    #[test]
    fn pieces_are_joined_by_line_breaks_and_an_image_splits_the_text() {
        let mut output = Output::default();
        assert!(output.is_empty());
        output.text("one");
        output.text("two\nlines");
        output.image("tmp/a.png", "image/png", 10);
        output.text("after");
        assert_eq!(
            texts(&output.into_content()),
            ["one\ntwo\nlines", "<tmp/a.png>", "after"]
        );
        assert!(Output::default().into_content().is_empty());
    }

    #[test]
    fn text_over_the_limit_is_cut_with_the_note() {
        let mut output = Output::default();
        output.text("a".repeat(30_000));
        output.text("한".repeat(2_000));
        output.text("never shown");
        let content = output.into_content();
        let [ContentPart::Text { text }] = content.as_slice() else {
            panic!("one block expected");
        };
        let body = text.strip_suffix(OUTPUT_TRUNCATED).unwrap();
        let body = body.strip_suffix('\n').unwrap();
        // 30,000 bytes, a line break and as many whole characters as fit.
        assert_eq!(body.len(), 30_000 + 1 + 2_766);
        assert!(body.len() <= OUTPUT_MAX_BYTES);
        assert!(body.ends_with('한'));
        assert!(!text.contains("never shown"));

        // Exactly the limit is not cut.
        let mut output = Output::default();
        output.text("b".repeat(OUTPUT_MAX_BYTES));
        assert_eq!(
            output.into_content()[0],
            ContentPart::text("b".repeat(OUTPUT_MAX_BYTES))
        );
        let mut output = Output::default();
        output.text("b".repeat(OUTPUT_MAX_BYTES + 1));
        let content = output.into_content();
        assert_eq!(
            content[0],
            ContentPart::text(format!(
                "{}\n{OUTPUT_TRUNCATED}",
                "b".repeat(OUTPUT_MAX_BYTES)
            ))
        );
    }

    #[test]
    fn the_newest_four_images_within_four_mebibytes_stay() {
        let mut output = Output::default();
        for index in 1..=6 {
            output.text(format!("shot {index}"));
            output.image(format!("tmp/{index}.png"), "image/png", 1_000);
        }
        assert_eq!(
            texts(&output.into_content()),
            [
                "shot 1\nshot 2\nshot 3",
                "<tmp/3.png>",
                "shot 4",
                "<tmp/4.png>",
                "shot 5",
                "<tmp/5.png>",
                "shot 6",
                "<tmp/6.png>",
                "[2 older or oversized image(s) omitted from model context.]"
            ]
        );

        // An image that is too large by itself is left out; older ones that
        // still fit beside the newer ones stay.
        let mut output = Output::default();
        output.image("tmp/old.png", "image/png", 1024 * 1024);
        output.image("tmp/huge.png", "image/png", MAX_IMAGE_BYTES + 1);
        output.image("tmp/new.png", "image/png", 3 * 1024 * 1024);
        assert_eq!(
            texts(&output.into_content()),
            [
                "<tmp/old.png>",
                "<tmp/new.png>",
                "[1 older or oversized image(s) omitted from model context.]"
            ]
        );
    }

    #[test]
    fn image_formats_are_read_from_the_first_bytes() {
        assert_eq!(image_format(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(image_format(b"\xff\xd8\xff\xe0...."), Some("jpeg"));
        assert_eq!(image_format(b"GIF89a...."), Some("gif"));
        assert_eq!(image_format(b"RIFF\x00\x00\x00\x00WEBPVP8 "), Some("webp"));
        assert_eq!(image_format(b"<svg></svg>"), None);
        assert_eq!(image_format(b""), None);
        assert_eq!(image_extension("jpeg"), "jpg");
        assert_eq!(image_extension("webp"), "webp");
        assert_eq!(image_extension("png"), "png");
    }
}
