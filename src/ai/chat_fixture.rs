//! Account-free chat provider for the CEF shell tests (debug builds only).
//!
//! `NARU_TEST_CHAT_FIXTURE=echo` reports both providers as connected, offers
//! one model and answers a message with the message itself (the prompt and,
//! as a real provider would receive them, its attachments) in a few pieces.
//! Every image it was given adds a line `[image <name> <width>x<height>
//! <bytes>]` to the end (docs/CEF_C11_FILES.md).
//! Instructions, when there are any, come first as
//! `[instructions]\n…\n[/instructions]\n` (docs/CEF_C8_MEMORY.md).
//! `slow` waits between the pieces so cancellation can be exercised. Nothing
//! here touches an account, a CLI or the network.

use super::{user_content, AiEvent, AiModel, Cancel, ChatRequest, Provider, Sink};
use std::time::{Duration, Instant};

pub(super) const MODEL_ID: &str = "fixture-echo";
const CONFIG_ERROR: &str = "대화 시험 설정이 올바르지 않습니다.";
const PIECES: usize = 4;
const SLOW_PAUSE: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatFixture {
    Echo,
    Slow,
}

impl ChatFixture {
    pub(super) fn from_environment() -> Result<Option<Self>, String> {
        match std::env::var_os("NARU_TEST_CHAT_FIXTURE") {
            None => Ok(None),
            Some(value) => match value.to_str() {
                Some("echo") => Ok(Some(Self::Echo)),
                Some("slow") => Ok(Some(Self::Slow)),
                _ => Err(CONFIG_ERROR.into()),
            },
        }
    }

    fn pause(self) -> Duration {
        match self {
            Self::Echo => Duration::ZERO,
            Self::Slow => SLOW_PAUSE,
        }
    }
}

pub(super) fn publish_status(provider: Provider, sink: &Sink) {
    sink(AiEvent::Status {
        provider,
        available: true,
        connected: true,
        account: Some("fixture@naru.test".into()),
        detail: "시험용 대화 공급자입니다.".into(),
    });
    sink(AiEvent::Models {
        provider,
        models: vec![AiModel {
            id: MODEL_ID.into(),
            name: "Fixture Echo".into(),
            ..AiModel::default()
        }],
    });
}

/// The prompt split into at most `PIECES` runs of whole characters.
fn pieces(prompt: &str) -> Vec<String> {
    let chars: Vec<char> = prompt.chars().collect();
    let size = chars.len().div_ceil(PIECES).max(1);
    chars
        .chunks(size)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

/// The echo: the instructions the provider was given (so a test can see
/// what reached it, such as the memory block), then the user message.
fn answer(request: &ChatRequest) -> String {
    let mut content = user_content(request);
    for image in &request.images {
        content.push_str(&format!(
            "\n[image {} {}x{} {}]",
            image.name,
            image.width,
            image.height,
            image.data.len()
        ));
    }
    match request
        .instructions
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        Some(instructions) => {
            format!("[instructions]\n{instructions}\n[/instructions]\n{content}")
        }
        None => content,
    }
}

pub(super) fn send(
    fixture: ChatFixture,
    request: &ChatRequest,
    cancel: &Cancel,
    sink: &Sink,
) -> Result<(), String> {
    for text in pieces(&answer(request)) {
        let resume = Instant::now() + fixture.pause();
        while Instant::now() < resume {
            cancel.check()?;
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.check()?;
        sink(AiEvent::Delta {
            provider: request.provider,
            request_id: request.request_id,
            text,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_come_before_the_echo_only_when_there_are_any() {
        let mut request = ChatRequest {
            request_id: 1,
            provider: Provider::OpenAiCodex,
            model: MODEL_ID.into(),
            prompt: "질문".into(),
            instructions: None,
            context: Vec::new(),
            images: Vec::new(),
            image_provenance: None,
            history: Vec::new(),
        };
        assert_eq!(answer(&request), "질문");
        request.instructions = Some(
            " 
"
            .into(),
        );
        assert_eq!(answer(&request), "질문");
        request.instructions = Some(
            "짧게 답한다
- 기억"
                .into(),
        );
        assert_eq!(
            answer(&request),
            "[instructions]
짧게 답한다
- 기억
[/instructions]
질문"
        );
    }

    #[test]
    fn every_image_adds_a_line_with_its_name_size_and_bytes() {
        use crate::ai::ImageInput;
        use crate::file_attach::{samples, ImageData, ImageFormat};
        let image = |name: &str, format, width, height, bytes: Vec<u8>| ImageInput {
            name: name.into(),
            format,
            width,
            height,
            data: ImageData::new(bytes),
        };
        let request = ChatRequest {
            request_id: 1,
            provider: Provider::OpenAiCodex,
            model: MODEL_ID.into(),
            prompt: "무엇이 보이나요".into(),
            instructions: None,
            context: Vec::new(),
            images: vec![
                image(
                    "화면 1.png",
                    ImageFormat::Png,
                    640,
                    480,
                    samples::png(640, 480),
                ),
                image("b.gif", ImageFormat::Gif, 2, 3, samples::gif(2, 3)),
            ],
            image_provenance: None,
            history: Vec::new(),
        };
        assert_eq!(
            answer(&request),
            "무엇이 보이나요\n[image 화면 1.png 640x480 45]\n[image b.gif 2x3 14]"
        );
    }

    #[test]
    fn prompt_is_split_into_a_few_pieces_that_rebuild_it() {
        for prompt in ["가", "안녕하세요 나루", "abcdefghij", &"한".repeat(8_000)] {
            let parts = pieces(prompt);
            assert!((1..=PIECES).contains(&parts.len()), "{}", parts.len());
            assert_eq!(parts.concat(), prompt);
        }
        assert_eq!(pieces("abcdefgh"), ["ab", "cd", "ef", "gh"]);
    }
}
