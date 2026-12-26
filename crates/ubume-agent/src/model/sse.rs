//! Server-sent events, split as each SDK splits them.

/// One event: its name, its data lines joined, and the lines it was read from.
pub(super) struct SseEvent {
    pub name: Option<String>,
    pub data: String,
    pub raw: Vec<String>,
}

/// Which SDK's line rules apply. They differ on a carriage return at the end of a read, and on
/// an event that no blank line closes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    Openai,
    Anthropic,
}

pub(super) struct Sse {
    dialect: Dialect,
    buffer: Vec<u8>,
    name: Option<String>,
    data: Vec<String>,
    raw: Vec<String>,
}

impl Sse {
    pub fn new(dialect: Dialect) -> Sse {
        Sse {
            dialect,
            buffer: Vec::new(),
            name: None,
            data: Vec::new(),
            raw: Vec::new(),
        }
    }

    /// Takes the next bytes and returns the events they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(bytes);
        self.lines(false)
    }

    /// The events left when the body has ended.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = self.lines(true);
        if !self.buffer.is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            events.extend(self.line(&rest));
        }
        // Only the Anthropic reader hands over an event no blank line closed.
        if self.dialect == Dialect::Anthropic {
            events.extend(self.flush());
        }
        events
    }

    fn lines(&mut self, ended: bool) -> Vec<SseEvent> {
        let mut events = Vec::new();
        let mut start = 0;
        let buffer = std::mem::take(&mut self.buffer);
        while let Some(found) = buffer[start..]
            .iter()
            .position(|byte| *byte == b'\n' || *byte == b'\r')
        {
            let end = start + found;
            let mut next = end + 1;
            if buffer[end] == b'\r' {
                match buffer.get(next) {
                    Some(b'\n') => next += 1,
                    // The OpenAI reader waits to see whether a line feed follows.
                    None if !ended && self.dialect == Dialect::Openai => break,
                    _ => {}
                }
            }
            events.extend(self.line(&buffer[start..end]));
            start = next;
        }
        self.buffer = buffer[start..].to_vec();
        events
    }

    fn line(&mut self, bytes: &[u8]) -> Option<SseEvent> {
        let text = String::from_utf8_lossy(bytes);
        let line = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if line.is_empty() {
            return self.flush();
        }
        self.raw.push(line.to_string());
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
        None
    }

    fn flush(&mut self) -> Option<SseEvent> {
        let named = self.name.as_ref().is_some_and(|name| !name.is_empty());
        if !named && self.data.is_empty() {
            return None;
        }
        Some(SseEvent {
            name: self.name.take(),
            data: std::mem::take(&mut self.data).join("\n"),
            raw: std::mem::take(&mut self.raw),
        })
    }
}
