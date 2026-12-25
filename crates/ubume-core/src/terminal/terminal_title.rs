//! The terminal window title: what the app intends it to be, the escape sequences that set
//! it, and the removal of title sequences that child processes print, so a provider or shell
//! can never rename the window.
//!
//! Nothing here writes to the terminal. Title writes go to a caller-supplied sink and the
//! terminal crate owns the real output.

use std::sync::RwLock;

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::config::settings::{APP_NAME, TerminalTitleMode, format_terminal_title_path};
use crate::host::Host;
use crate::perf::{self, Channel};

/// The title used when there is no usable one.
const DEFAULT_TERMINAL_TITLE: &str = APP_NAME;

/// Longest pending (unterminated) title sequence a stream stripper carries between chunks,
/// in UTF-16 units. Longer pending text cannot be a real title, so it is released as
/// ordinary output; this bounds both carryover memory and rescanning. Complete strings are
/// scanned in linear time and are never truncated.
const MAX_PENDING_TITLE_SEQUENCE_LENGTH: usize = 65536;

/// Lifecycle context recorded with title diagnostics. Diagnostics only: nothing reads it
/// back, so one process-wide value is enough.
static LIFECYCLE_STATE: RwLock<String> = RwLock::new(String::new());

fn lifecycle_state() -> String {
    let state = LIFECYCLE_STATE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.is_empty() {
        "unknown".to_string()
    } else {
        state.clone()
    }
}

/// Updates the lifecycle context recorded with title diagnostics; writes nothing.
pub fn set_terminal_title_lifecycle_state(state: &str) {
    *LIFECYCLE_STATE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = state.to_string();
}

/// A title header found in text: `ESC ] {0,1,2} ;` or its C1 form `U+009D {0,1,2} ;`.
#[derive(Debug, Clone, Copy)]
struct OscTitleStart {
    /// Byte offset of the header.
    index: usize,
    /// Byte length of the header.
    header_len: usize,
    /// The digit after the opener: `b'0'`, `b'1'` or `b'2'`.
    osc_code: u8,
}

/// The next title header at or after byte offset `from`.
fn find_next_osc_title_start(text: &[u8], from: usize) -> Option<OscTitleStart> {
    let is_code = |byte: u8| matches!(byte, b'0' | b'1' | b'2');
    let mut index = from;
    while index < text.len() {
        let byte = text[index];
        if byte == 0x1b
            && index + 3 < text.len()
            && text[index + 1] == b']'
            && is_code(text[index + 2])
            && text[index + 3] == b';'
        {
            return Some(OscTitleStart {
                index,
                header_len: 4,
                osc_code: text[index + 2],
            });
        }
        // U+009D is C2 9D in UTF-8.
        if byte == 0xC2
            && index + 3 < text.len()
            && text[index + 1] == 0x9D
            && is_code(text[index + 2])
            && text[index + 3] == b';'
        {
            return Some(OscTitleStart {
                index,
                header_len: 4,
                osc_code: text[index + 2],
            });
        }
        index += 1;
    }
    None
}

/// The first BEL, C1 ST (U+009C) or ST (`ESC \`) at or after `from`: where the title text
/// ends and where the sequence ends.
fn find_osc_sequence_end(text: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut index = from;
    while index < text.len() {
        let byte = text[index];
        if byte == 0x07 {
            return Some((index, index + 1));
        }
        // U+009C is C2 9C in UTF-8.
        if byte == 0xC2 && text.get(index + 1) == Some(&0x9C) {
            return Some((index, index + 2));
        }
        if byte == 0x1b && text.get(index + 1) == Some(&b'\\') {
            return Some((index, index + 2));
        }
        index += 1;
    }
    None
}

/// Byte offset of the first unterminated title sequence, or of a trailing partial opener
/// (`ESC`, `ESC ]`, `ESC ] 0`, U+009D, U+009D 0, and the digits 1 and 2) that the next
/// chunk may complete.
fn find_incomplete_osc_title_start(text: &[u8]) -> Option<usize> {
    let mut position = 0;
    while position < text.len() {
        let Some(start) = find_next_osc_title_start(text, position) else {
            break;
        };
        match find_osc_sequence_end(text, start.index + start.header_len) {
            None => return Some(start.index),
            Some((_, end)) => position = end,
        }
    }
    let rest = &text[position.min(text.len())..];
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for code in *b"012" {
        candidates.push(vec![0x1b, b']', code]);
    }
    candidates.push(vec![0x1b, b']']);
    for code in *b"012" {
        candidates.push(vec![0xC2, 0x9D, code]);
    }
    candidates.push(vec![0x1b]);
    candidates.push(vec![0xC2, 0x9D]);
    // Order by length in UTF-16 units (U+009D is one), longest first.
    let units = |candidate: &[u8]| {
        std::str::from_utf8(candidate)
            .map(|text| text.chars().count())
            .unwrap_or(0)
    };
    candidates.sort_by_key(|candidate| std::cmp::Reverse(units(candidate)));
    candidates
        .iter()
        .find(|candidate| rest.ends_with(candidate))
        .map(|candidate| text.len() - candidate.len())
}

crate::string_enum! {
    /// Which stream title output was seen on.
    pub enum TitleStream {
        Stdout = "stdout",
        Stderr = "stderr",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// Who produced the output being checked for title sequences.
    pub enum TitleOrigin {
        Ubume = "ubume",
        Child = "child",
        Shell = "shell",
        CodexCli = "codex-cli",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// What happened to a title sequence that was found.
    pub enum TitleAction {
        Observed = "observed",
        Stripped = "stripped",
        Allowed = "allowed",
    }
}

/// Where output checked for title sequences came from, for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTraceContext {
    /// The code location that produced the output.
    pub source: String,
    pub stream: TitleStream,
    pub origin: TitleOrigin,
    /// What is done with sequences found; `observed` when absent.
    pub action: Option<TitleAction>,
    /// The lifecycle state to record; the current one when absent.
    pub lifecycle_state: Option<String>,
}

impl TitleTraceContext {
    /// A context with no action or lifecycle override.
    pub fn new(source: &str, stream: TitleStream, origin: TitleOrigin) -> TitleTraceContext {
        TitleTraceContext {
            source: source.to_string(),
            stream,
            origin,
            action: None,
            lifecycle_state: None,
        }
    }
}

fn record(event: &str, fill: impl FnOnce(&mut Object)) {
    perf::trace(Channel::TerminalTitle, event, || {
        let mut fields = Object::new();
        fields.insert("lifecycleState".to_string(), Value::from(lifecycle_state()));
        fill(&mut fields);
        fields
    });
}

/// Records each complete title sequence in `text` when diagnostics are on. Returns whether
/// any complete sequence was found.
pub fn trace_terminal_title_sequences(text: &str, context: &TitleTraceContext) -> bool {
    let bytes = text.as_bytes();
    let mut found = false;
    let mut position = 0;
    while position < bytes.len() {
        let Some(header) = find_next_osc_title_start(bytes, position) else {
            break;
        };
        let start = header.index;
        let Some((content_end, end)) = find_osc_sequence_end(bytes, start + header.header_len)
        else {
            break;
        };
        found = true;
        record("terminalTitleSequence", |fields| {
            let title = &text[start + header.header_len..content_end];
            fields.insert("source".into(), Value::from(context.source.clone()));
            fields.insert("stream".into(), Value::from(context.stream.id()));
            fields.insert("origin".into(), Value::from(context.origin.id()));
            fields.insert(
                "action".into(),
                Value::from(context.action.unwrap_or(TitleAction::Observed).id()),
            );
            if let Some(state) = &context.lifecycle_state {
                fields.insert("lifecycleState".into(), Value::from(state.clone()));
            }
            let osc = match header.osc_code {
                b'2' => "OSC 2",
                b'1' => "OSC 1",
                _ => "OSC 0",
            };
            fields.insert("osc".into(), Value::from(osc));
            fields.insert("title".into(), Value::from(title));
            fields.insert(
                "containsWindowsSystem".into(),
                Value::from(title.to_lowercase().contains("c:\\windows\\system")),
            );
            fields.insert("bytes".into(), Value::from(end - start));
        });
        position = end;
    }
    found
}

/// Removes every complete title sequence from `text`. An unterminated one is left as it is.
pub fn strip_terminal_title_sequences(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut result = String::with_capacity(text.len());
    let mut position = 0;
    while position < bytes.len() {
        let Some(header) = find_next_osc_title_start(bytes, position) else {
            result.push_str(&text[position..]);
            break;
        };
        let start = header.index;
        result.push_str(&text[position..start]);
        match find_osc_sequence_end(bytes, start + header.header_len) {
            None => {
                result.push_str(&text[start..]);
                break;
            }
            Some((_, end)) => position = end,
        }
    }
    result
}

/// [`strip_terminal_title_sequences`] for one chunk of raw output, decoded as UTF-8 with
/// invalid bytes replaced. Use [`TerminalTitleSequenceStripper`] when a sequence may span
/// chunks.
pub fn strip_terminal_title_sequences_from_chunk(chunk: &[u8]) -> String {
    strip_terminal_title_sequences(&String::from_utf8_lossy(chunk))
}

/// A streaming UTF-8 decoder: a character split across chunks is reassembled instead of
/// becoming U+FFFD, and invalid bytes become U+FFFD as Node's `StringDecoder` makes them.
#[derive(Debug, Clone, Default)]
pub struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

/// How many bytes at the end of `bytes` start a character that is not finished yet: the
/// look-back Node's `StringDecoder` does over the last three bytes.
fn incomplete_tail(bytes: &[u8]) -> usize {
    let check = |byte: u8| -> i8 {
        if byte <= 0x7f {
            0
        } else if byte >> 5 == 0x06 {
            2
        } else if byte >> 4 == 0x0e {
            3
        } else if byte >> 3 == 0x1e {
            4
        } else if byte >> 6 == 0x02 {
            -1
        } else {
            -2
        }
    };
    let length = bytes.len();
    for back in 1..=3usize {
        if back > length {
            return 0;
        }
        let needed = check(bytes[length - back]);
        if needed >= 0 {
            let needed = needed as usize;
            return if needed > back { back } else { 0 };
        }
        if needed == -2 {
            return 0;
        }
    }
    0
}

impl Utf8StreamDecoder {
    pub fn new() -> Utf8StreamDecoder {
        Utf8StreamDecoder::default()
    }

    /// Decodes `chunk`, keeping an unfinished final character for the next call.
    pub fn write(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        let keep = incomplete_tail(&bytes);
        let split = bytes.len() - keep;
        self.pending = bytes[split..].to_vec();
        String::from_utf8_lossy(&bytes[..split]).into_owned()
    }

    /// Decodes whatever is still held, replacing an unfinished character.
    pub fn end(&mut self) -> String {
        let bytes = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Removes title sequences from a stream of output, holding back a sequence split across
/// chunks until it is complete. Raw chunks are decoded as streaming UTF-8.
#[derive(Debug, Clone)]
pub struct TerminalTitleSequenceStripper {
    context: TitleTraceContext,
    carryover: String,
    decoder: Utf8StreamDecoder,
}

impl TerminalTitleSequenceStripper {
    /// A stripper that records what it removes under `context`.
    pub fn new(context: TitleTraceContext) -> TerminalTitleSequenceStripper {
        TerminalTitleSequenceStripper {
            context: TitleTraceContext {
                action: Some(TitleAction::Stripped),
                ..context
            },
            carryover: String::new(),
            decoder: Utf8StreamDecoder::new(),
        }
    }

    fn strip(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        if trace_terminal_title_sequences(text, &self.context) {
            strip_terminal_title_sequences(text)
        } else {
            text.to_string()
        }
    }

    /// Strips one chunk of raw output.
    pub fn process_bytes(&mut self, chunk: &[u8]) -> String {
        let text = self.decoder.write(chunk);
        self.process(&text)
    }

    /// Strips one chunk of decoded output.
    pub fn process(&mut self, text: &str) -> String {
        let mut input = std::mem::take(&mut self.carryover);
        input.push_str(text);
        if let Some(start) = find_incomplete_osc_title_start(input.as_bytes())
            && js::utf16_len(&input[start..]) <= MAX_PENDING_TITLE_SEQUENCE_LENGTH
        {
            self.carryover = input[start..].to_string();
            return self.strip(&input[..start]);
        }
        self.strip(&input)
    }

    /// Releases what is held at the end of the stream.
    pub fn flush(&mut self) -> String {
        let mut remaining = std::mem::take(&mut self.carryover);
        remaining.push_str(&self.decoder.end());
        self.strip(&remaining)
    }
}

/// Writes `chunk` through `write` with title sequences removed, unless the context allows
/// them. Returns what `write` returned; true when nothing was left to write.
pub fn write_guarded_terminal_output(
    write: &mut dyn FnMut(&str) -> bool,
    chunk: &str,
    context: &TitleTraceContext,
) -> bool {
    if context.action == Some(TitleAction::Allowed) {
        return write(chunk);
    }
    let stripped_context = TitleTraceContext {
        action: Some(TitleAction::Stripped),
        ..context.clone()
    };
    let found = trace_terminal_title_sequences(chunk, &stripped_context);
    let safe = if found {
        strip_terminal_title_sequences(chunk)
    } else {
        chunk.to_string()
    };
    if safe.is_empty() {
        return true;
    }
    write(&safe)
}

/// Removes ESC, replaces the other control characters (C0, DEL and C1) with spaces, drops
/// the direction marks and overrides, and trims the title.
pub fn sanitize_terminal_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|&scalar| scalar != '\u{1b}')
        .map(|scalar| {
            if matches!(scalar, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}') {
                ' '
            } else {
                scalar
            }
        })
        .filter(|scalar| {
            !matches!(
                scalar,
                '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        })
        .collect();
    js::trim(&cleaned).to_string()
}

fn looks_like_raw_windows_path(title: &str) -> bool {
    let trimmed = js::trim(title).as_bytes();
    (trimmed.len() >= 3
        && trimmed[0].is_ascii_alphabetic()
        && trimmed[1] == b':'
        && matches!(trimmed[2], b'\\' | b'/'))
        || trimmed.starts_with(b"\\\\")
}

/// The title to show for `title`: sanitized, or the app's name when it is absent, blank or
/// a raw Windows path.
pub fn normalize_terminal_title(title: Option<&str>) -> String {
    let clean = sanitize_terminal_title(title.unwrap_or(""));
    if clean.is_empty() || looks_like_raw_windows_path(&clean) {
        DEFAULT_TERMINAL_TITLE.to_string()
    } else {
        clean
    }
}

/// The escape sequences that set the window title (OSC 0 and OSC 2, for compatibility).
pub fn build_terminal_title_sequence(title: &str) -> String {
    let safe = normalize_terminal_title(Some(title));
    format!("\x1b]0;{safe}\x07\x1b]2;{safe}\x07")
}

/// Options for one title write.
#[derive(Debug, Clone, Copy, Default)]
pub struct TitleWriteOptions<'a> {
    /// Write even when the title is the one last written.
    pub force: Option<bool>,
    /// Why the title is written, for diagnostics.
    pub reason: Option<&'a str>,
}

/// The title the app intends and the one it last wrote, so unchanged titles are not
/// rewritten. One per terminal; the caller owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTitleState {
    last_written: String,
    intended: String,
}

impl Default for TerminalTitleState {
    fn default() -> TerminalTitleState {
        TerminalTitleState {
            last_written: String::new(),
            intended: DEFAULT_TERMINAL_TITLE.to_string(),
        }
    }
}

impl TerminalTitleState {
    /// A state with nothing written and the app's name intended.
    pub fn new() -> TerminalTitleState {
        TerminalTitleState::default()
    }

    /// Records the normalized intended title and writes it unless it is already showing.
    /// Returns the intended title.
    pub fn set_intended(
        &mut self,
        title: Option<&str>,
        options: TitleWriteOptions<'_>,
        write: &mut dyn FnMut(&str),
    ) -> String {
        self.intended = normalize_terminal_title(title);
        let intended = self.intended.clone();
        self.write_title(
            &intended,
            TitleWriteOptions {
                reason: Some(options.reason.unwrap_or("set-intended-title")),
                ..options
            },
            write,
        );
        intended
    }

    /// The intended title.
    pub fn intended(&self) -> &str {
        &self.intended
    }

    /// Writes the intended title again; forced unless the options say otherwise.
    pub fn reassert_intended(
        &mut self,
        options: TitleWriteOptions<'_>,
        write: &mut dyn FnMut(&str),
    ) {
        let intended = self.intended.clone();
        self.write_title(
            &intended,
            TitleWriteOptions {
                force: Some(options.force.unwrap_or(true)),
                reason: Some(options.reason.unwrap_or("reassert-intended-title")),
            },
            write,
        );
    }

    /// Writes a sanitized title through `write`, skipping a title identical to the last one
    /// written unless forced.
    pub fn write_title(
        &mut self,
        title: &str,
        options: TitleWriteOptions<'_>,
        write: &mut dyn FnMut(&str),
    ) {
        let clean = normalize_terminal_title(Some(title));
        let force = options.force.unwrap_or(false);
        let reason = options.reason.unwrap_or("unknown");
        if !force && clean == self.last_written {
            record("debug", |fields| {
                fields.insert(
                    "message".into(),
                    Value::from(format!(
                        "skipped title=\"{clean}\" reason={reason} (unchanged)"
                    )),
                );
            });
            return;
        }
        self.last_written = clean.clone();
        let sequence = build_terminal_title_sequence(&clean);
        perf::trace(Channel::Render, "terminalWrite", || {
            let mut fields = Object::new();
            fields.insert("stream".into(), Value::from("stdout"));
            fields.insert(
                "source".into(),
                Value::from(format!("terminalTitle:{reason}")),
            );
            // The sequence itself, so the record is classified as a title write.
            fields.insert("chunk".into(), Value::from(sequence.clone()));
            fields
        });
        record("ubumeTitleWrite", |fields| {
            fields.insert("title".into(), Value::from(clean.clone()));
            fields.insert("reason".into(), Value::from(reason));
            fields.insert("force".into(), Value::from(force));
            fields.insert("bytes".into(), Value::from(sequence.len()));
        });
        write(&sequence);
    }

    /// The same as [`TerminalTitleState::write_title`].
    pub fn set_terminal_title(
        &mut self,
        title: &str,
        options: TitleWriteOptions<'_>,
        write: &mut dyn FnMut(&str),
    ) {
        self.write_title(title, options, write);
    }
}

/// The title for a title mode: the workspace name in `dir` mode when there is one,
/// otherwise the app name (`Ubume` when none or an empty one is given).
pub fn compute_terminal_title(
    mode: TerminalTitleMode,
    workspace_name: Option<&str>,
    app_name: Option<&str>,
) -> String {
    let app_name = app_name.filter(|name| !name.is_empty()).unwrap_or(APP_NAME);
    if mode == TerminalTitleMode::Dir {
        return workspace_name
            .filter(|name| !name.is_empty())
            .unwrap_or(app_name)
            .to_string();
    }
    app_name.to_string()
}

/// The label of the title setting for a workspace.
pub fn format_terminal_title_label(
    workspace_root: &str,
    mode: TerminalTitleMode,
    host: &Host,
) -> String {
    format_terminal_title_path(workspace_root, mode, host)
}

/// The title text for a workspace and title mode, or the app's name when that is empty.
pub fn derive_terminal_title(workspace_root: &str, mode: TerminalTitleMode, host: &Host) -> String {
    let title = format_terminal_title_path(workspace_root, mode, host);
    if title.is_empty() {
        DEFAULT_TERMINAL_TITLE.to_string()
    } else {
        title
    }
}

/// Writes the title sequences for `title` (the app's name when absent) without consulting
/// or changing any title state.
pub fn reassert_terminal_title(title: Option<&str>, write: &mut dyn FnMut(&str)) {
    write(&build_terminal_title_sequence(
        title.unwrap_or(DEFAULT_TERMINAL_TITLE),
    ));
}
