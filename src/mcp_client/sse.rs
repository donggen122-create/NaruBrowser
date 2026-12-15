//! Server-sent events as the Streamable HTTP transport reads them: fed with
//! the bytes of a response as they arrive, it hands out the events that are
//! complete.

/// One event of a stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SseEvent {
    /// The `id` field of this event, if it has one.
    pub id: Option<String>,
    /// The `data` lines, joined with a line break.
    pub data: String,
    /// The `retry` field in milliseconds.
    pub retry: Option<u64>,
}

/// An event larger than the limit; the stream cannot be read any further.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooLarge;

pub(super) struct SseParser {
    limit: usize,
    /// The bytes of the line that is not complete yet.
    line: Vec<u8>,
    event: SseEvent,
    /// Bytes of the event that is being put together.
    size: usize,
    /// The event has a field: a blank line hands it out.
    pending: bool,
    /// The event has a `data` line: the next one starts on a new line.
    has_data: bool,
}

impl SseParser {
    /// `limit` is the most bytes one event may have.
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            line: Vec::new(),
            event: SseEvent::default(),
            size: 0,
            pending: false,
            has_data: false,
        }
    }

    /// Takes the next bytes of the stream and appends the events they end.
    pub(super) fn push(&mut self, bytes: &[u8], out: &mut Vec<SseEvent>) -> Result<(), TooLarge> {
        for &byte in bytes {
            if byte != b'\n' {
                self.size += 1;
                if self.size > self.limit {
                    return Err(TooLarge);
                }
                self.line.push(byte);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if line.is_empty() {
                self.dispatch(out);
            } else {
                self.field(&String::from_utf8_lossy(line));
            }
        }
        Ok(())
    }

    /// The end of the stream: an event without its closing blank line is
    /// handed out too.
    pub(super) fn finish(&mut self, out: &mut Vec<SseEvent>) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            self.field(&String::from_utf8_lossy(line));
        }
        self.dispatch(out);
    }

    fn field(&mut self, line: &str) {
        // A line that starts with a colon is a comment.
        let (name, value) = match line.split_once(':') {
            Some(("", _)) => return,
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match name {
            "data" => {
                if std::mem::replace(&mut self.has_data, true) {
                    self.event.data.push('\n');
                }
                self.event.data.push_str(value);
            }
            "id" if !value.contains('\0') => self.event.id = Some(value.to_owned()),
            "retry" => {
                if let Ok(retry) = value.parse() {
                    self.event.retry = Some(retry);
                }
            }
            // `event` and unknown fields say nothing the transport needs.
            _ => return,
        }
        self.pending = true;
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        self.size = 0;
        self.has_data = false;
        if std::mem::take(&mut self.pending) {
            out.push(std::mem::take(&mut self.event));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(chunks: &[&str]) -> Vec<SseEvent> {
        let mut parser = SseParser::new(1024);
        let mut events = Vec::new();
        for chunk in chunks {
            parser.push(chunk.as_bytes(), &mut events).unwrap();
        }
        parser.finish(&mut events);
        events
    }

    fn event(id: Option<&str>, data: &str, retry: Option<u64>) -> SseEvent {
        SseEvent {
            id: id.map(str::to_owned),
            data: data.to_owned(),
            retry,
        }
    }

    #[test]
    fn events_are_put_together_from_any_split_of_the_stream() {
        let text = ": keep-alive\r\n\r\nevent: message\r\nid: 7\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\nretry: 250\n\nid:8\ndata:last";
        let expected = [
            event(Some("7"), "{\"a\":\n1}", None),
            event(None, "", Some(250)),
            event(Some("8"), "last", None),
        ];
        assert_eq!(parse(&[text]), expected);
        // Byte by byte gives the same events.
        let bytes: Vec<String> = text.chars().map(String::from).collect();
        let chunks: Vec<&str> = bytes.iter().map(String::as_str).collect();
        assert_eq!(parse(&chunks), expected);
        assert!(parse(&[": only a comment\n\n\n"]).is_empty());
        // An event that only primes the stream has an id and no data.
        assert_eq!(parse(&["id: 1\ndata:\n\n"]), [event(Some("1"), "", None)]);
    }

    #[test]
    fn an_event_over_the_limit_ends_the_reading() {
        let mut parser = SseParser::new(16);
        let mut events = Vec::new();
        assert_eq!(parser.push(b"data: 123456\n\n", &mut events), Ok(()));
        assert_eq!(events.len(), 1);
        // The limit is for one event, not for the stream.
        assert_eq!(parser.push(b"data: abcdef\n\n", &mut events), Ok(()));
        assert_eq!(
            parser.push(b"data: 0123456789abcdef\n", &mut events),
            Err(TooLarge)
        );
    }
}
