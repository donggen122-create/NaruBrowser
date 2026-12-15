//! A line-oriented terminal attached to one ordinary conversation.
use super::{
    message_text, parse_sessions, MessageText, SessionCommand, BAD_MESSAGE_TEXT, MAX_MESSAGE_CHARS,
    OUTPUT_ERROR,
};
use serde_json::json;
use std::io::{BufRead, Read, Write};

const GUIDE: &str = "한 줄을 입력하면 이 대화에 메시지를 보냅니다. /latest 최근 답변과 상태 · /wait [초] 실행 완료 대기 · /queue 대기 메시지 · /stop 실행 중단 · /exit 셸 종료. /로 시작하는 메시지는 //로 입력하세요.";
const UNKNOWN: &str = "셸 명령을 확인하세요. /help로 사용법을 볼 수 있습니다.";

fn command(id: &str, line: &str) -> Result<SessionCommand, &'static str> {
    if line.starts_with('/') && !line.starts_with("//") {
        let words: Vec<_> = line.split_ascii_whitespace().take(3).collect();
        return match words.as_slice() {
            ["/latest"] => Ok(SessionCommand::Latest(id.into())),
            ["/queue"] => Ok(SessionCommand::Queue(id.into())),
            ["/stop"] => Ok(SessionCommand::Stop(id.into())),
            ["/wait"] => parse_sessions(&["wait", id]),
            ["/wait", seconds] => parse_sessions(&["wait", id, "--timeout", seconds]),
            _ => Err(UNKNOWN),
        };
    }
    let text = if line.starts_with("//") {
        &line[1..]
    } else {
        line
    };
    Ok(SessionCommand::Send {
        id: id.into(),
        source: MessageText::Argument(message_text(text)?.into()),
    })
}

pub(super) fn run<W: Write>(
    id: &str,
    json: bool,
    terminal: bool,
    mut input: impl BufRead,
    output: &mut W,
    prompt: &mut impl Write,
    mut execute: impl FnMut(SessionCommand, &mut W) -> Result<u8, String>,
) -> Result<u8, String> {
    if terminal {
        writeln!(prompt, "나루 대화 {id}\n{GUIDE}").map_err(|_| OUTPUT_ERROR)?;
    }
    let mut first = true;
    let mut bytes = Vec::new();
    // UTF-8 scalars, optional BOM and CRLF. Bound allocations for piped input.
    let max_line = MAX_MESSAGE_CHARS * 4 + 5;
    loop {
        if terminal {
            write!(prompt, "나루> ")
                .and_then(|()| prompt.flush())
                .map_err(|_| OUTPUT_ERROR)?;
        }
        bytes.clear();
        let read = input
            .by_ref()
            .take(max_line as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| "표준 입력을 읽을 수 없습니다.")?;
        if read == 0 {
            return Ok(0);
        }
        if read > max_line {
            return Err(BAD_MESSAGE_TEXT.into());
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| "표준 입력을 UTF-8로 전달하세요.")?;
        let line = if first {
            text.trim_start_matches('\u{feff}')
        } else {
            text
        };
        first = false;
        let line = line.trim();
        match line {
            "" => continue,
            "/exit" => return Ok(0),
            "/help" => {
                if json {
                    writeln!(output, "{}", json!({"ok":true,"help":GUIDE}))
                } else {
                    writeln!(output, "{GUIDE}")
                }
                .and_then(|()| output.flush())
                .map_err(|_| OUTPUT_ERROR)?;
            }
            _ => {
                let action = match command(id, line) {
                    Ok(action) => action,
                    Err(error) => {
                        writeln!(prompt, "naru-cli: {error}").map_err(|_| OUTPUT_ERROR)?;
                        if terminal {
                            continue;
                        }
                        return Ok(2);
                    }
                };
                match execute(action, output) {
                    Ok(code) if code != 0 && !terminal => return Ok(code),
                    Err(error) if terminal && error != OUTPUT_ERROR => {
                        writeln!(prompt, "naru-cli: {error}").map_err(|_| OUTPUT_ERROR)?
                    }
                    Err(error) => return Err(error),
                    Ok(_) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "12345678-1234-4abc-8def-1234567890ab";

    #[test]
    fn shell_routes_messages_and_waits_in_one_session() {
        let mut calls = Vec::new();
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        let input =
            "\u{feff}안녕하세요\r\n//exit\n/queue\n/latest\n/wait 0\n/stop\n/exit\nunread\n";
        let code = run(
            ID,
            true,
            false,
            input.as_bytes(),
            &mut out,
            &mut errors,
            |action, _| {
                calls.push(action);
                Ok(0)
            },
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(errors.is_empty() && out.is_empty());
        assert_eq!(
            calls,
            vec![
                SessionCommand::Send {
                    id: ID.into(),
                    source: MessageText::Argument("안녕하세요".into())
                },
                SessionCommand::Send {
                    id: ID.into(),
                    source: MessageText::Argument("/exit".into())
                },
                SessionCommand::Queue(ID.into()),
                SessionCommand::Latest(ID.into()),
                SessionCommand::Wait {
                    id: ID.into(),
                    timeout: std::time::Duration::ZERO
                },
                SessionCommand::Stop(ID.into())
            ]
        );
    }

    #[test]
    fn shell_recovers_at_a_terminal_and_stops_a_failing_pipe() {
        for terminal in [false, true] {
            let mut calls = 0;
            let code = run(
                ID,
                false,
                terminal,
                "/wait typo\n/queue".as_bytes(),
                &mut Vec::new(),
                &mut Vec::new(),
                |_, _| {
                    calls += 1;
                    Ok(0)
                },
            )
            .unwrap();
            assert_eq!((code, calls), if terminal { (0, 1) } else { (2, 0) });
        }
        let mut calls = 0;
        let code = run(
            ID,
            true,
            false,
            "/wait 0\n/stop".as_bytes(),
            &mut Vec::new(),
            &mut Vec::new(),
            |_, _| {
                calls += 1;
                Ok(1)
            },
        )
        .unwrap();
        assert_eq!((code, calls), (1, 1));
    }
}
