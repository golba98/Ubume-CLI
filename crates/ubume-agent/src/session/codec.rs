//! The bytes of a log: independent Zstandard frames holding lines of JSON. References:
//! `dsh-session-persistence-jsonl` (frames, header and line scanner) and `dsh-session`
//! (`chunk-rows`, `seq-ranges`).

use std::io::{self, Read, Write};

use ubume_json::{Object, Value};
use zstd::stream::raw::{InBuffer, Operation, OutBuffer};

use crate::event::{Event, SessionHeader, SurfaceOp};

const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A whole number JavaScript holds exactly.
pub(super) fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER).then_some(number as i64)
}

/// [`safe_integer`] that is not negative.
pub(super) fn safe_count(value: Option<&Value>) -> Option<u64> {
    u64::try_from(safe_integer(value)?).ok()
}

/// Where the complete frames of a log lie, and where an incomplete last one starts.
pub(super) struct Frames {
    pub complete: Vec<(usize, usize)>,
    pub torn: Option<usize>,
}

/// Finds the frames from their headers, without decompressing.
pub(super) fn scan_frames(bytes: &[u8]) -> Result<Frames, String> {
    let mut complete = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        match frame_end(bytes, offset)? {
            Some(end) => {
                complete.push((offset, end));
                offset = end;
            }
            None => {
                return Ok(Frames {
                    complete,
                    torn: Some(offset),
                });
            }
        }
    }
    Ok(Frames {
        complete,
        torn: None,
    })
}

/// The end of the frame starting at `start`; `None` when the file ends inside it.
fn frame_end(bytes: &[u8], start: usize) -> Result<Option<usize>, String> {
    let corrupt = |what: &str, at: usize| {
        Err(format!(
            "corrupt Zstandard session log: {what} at byte {at}"
        ))
    };
    let Some(magic) = bytes.get(start..start + 4) else {
        return Ok(None);
    };
    if magic != MAGIC {
        return corrupt("invalid frame magic", start);
    }
    let Some(&descriptor) = bytes.get(start + 4) else {
        return Ok(None);
    };
    if descriptor & 24 != 0 {
        return corrupt("reserved frame-header bit", start + 4);
    }
    let size_flag = descriptor >> 6;
    let single_segment = descriptor & 32 != 0;
    let dictionary = match descriptor & 3 {
        3 => 4,
        other => usize::from(other),
    };
    let content_size = match size_flag {
        0 => usize::from(single_segment),
        flag => 1 << flag,
    };
    let mut offset = start + 5 + usize::from(!single_segment) + dictionary + content_size;
    loop {
        let Some(block) = bytes.get(offset..offset + 3) else {
            return Ok(None);
        };
        let block = u32::from_le_bytes([block[0], block[1], block[2], 0]);
        offset += 3;
        let kind = (block >> 1) & 3;
        if kind == 3 {
            return corrupt("reserved block type", offset - 3);
        }
        offset += if kind == 1 { 1 } else { (block >> 3) as usize };
        if offset > bytes.len() {
            return Ok(None);
        }
        if block & 1 != 0 {
            break;
        }
    }
    if descriptor & 4 != 0 {
        offset += 4;
    }
    Ok((offset <= bytes.len()).then_some(offset))
}

/// The text of one complete frame, its checksum verified.
pub(super) fn decode_frame(frame: &[u8]) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    zstd::stream::read::Decoder::with_buffer(frame)?
        .single_frame()
        .read_to_end(&mut text)?;
    Ok(text)
}

/// What can be read of a frame that was cut off; nothing when it cannot be decoded.
pub(super) fn decode_prefix(bytes: &[u8]) -> Vec<u8> {
    let decode = || -> io::Result<Vec<u8>> {
        let mut decoder = zstd::stream::raw::Decoder::new()?;
        let mut input = InBuffer::around(bytes);
        let mut chunk = vec![0; 128 * 1024];
        let mut text = Vec::new();
        loop {
            let consumed = input.pos;
            let mut output = OutBuffer::around(chunk.as_mut_slice());
            let hint = decoder.run(&mut input, &mut output)?;
            let produced = output.pos();
            text.extend_from_slice(&chunk[..produced]);
            let drained = input.pos == bytes.len() && produced < chunk.len();
            if hint == 0 || drained || (produced == 0 && input.pos == consumed) {
                return Ok(text);
            }
        }
    };
    decode().unwrap_or_default()
}

/// One checksummed frame of `text`.
pub(super) fn encode_frame(text: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
    encoder.include_checksum(true)?;
    encoder.write_all(text)?;
    encoder.finish()
}

/// The first line of a log.
pub(super) fn header_line(header: &SessionHeader) -> String {
    let mut line = Object::new();
    line.insert("type".into(), "session".into());
    line.insert("version".into(), header.version.into());
    line.insert("id".into(), header.id.as_str().into());
    line.insert("createdAt".into(), number(header.created_at));
    let mut text = |key: &str, value: &Option<String>| {
        if let Some(value) = value {
            line.insert(key.into(), value.as_str().into());
        }
    };
    text("cwd", &header.cwd);
    text("parentSession", &header.parent_session);
    if let Some(length) = header.seed_length {
        line.insert("seedLength".into(), length.into());
    }
    if let Some(origin) = &header.origin {
        line.insert("origin".into(), origin.as_str().into());
    }
    line.insert(
        "delegationDepth".into(),
        header.delegation_depth.unwrap_or(0).into(),
    );
    if let Some(preset) = &header.agent_preset {
        line.insert("agentPreset".into(), preset.as_str().into());
    }
    ubume_json::stringify(&Value::Object(line))
}

/// A number as JavaScript holds it.
pub(super) fn number(value: f64) -> Value {
    let mut value = Value::from(value);
    ubume_json::normalize(&mut value);
    value
}

/// Consecutive runs of three or more numbers become `[start, end]`.
fn encode_ranges(values: &[u64]) -> Value {
    if !values.windows(2).all(|pair| pair[1] > pair[0]) {
        return values.to_vec().into();
    }
    let mut encoded: Vec<Value> = Vec::new();
    for run in values.chunk_by(|a, b| a + 1 == *b) {
        match run {
            [first, _, .., last] => encoded.push(vec![*first, *last].into()),
            _ => encoded.extend(run.iter().map(|&value| Value::from(value))),
        }
    }
    encoded.into()
}

/// The reverse of [`encode_ranges`], for the entry numbered `limit`: no list is longer.
fn decode_ranges(value: &Value, limit: u64) -> Option<Vec<u64>> {
    let mut decoded = Vec::new();
    let mut ranged = false;
    for entry in value.as_array()? {
        let room = limit.checked_sub(decoded.len() as u64)?;
        if entry.is_number() {
            if room == 0 {
                return None;
            }
            decoded.push(safe_count(Some(entry))?);
            continue;
        }
        let [start, end] = entry.as_array()?.as_slice() else {
            return None;
        };
        let (start, end) = (safe_count(Some(start))?, safe_count(Some(end))?);
        if end < start || end - start >= room {
            return None;
        }
        decoded.extend(start..=end);
        ranged = true;
    }
    (!ranged || decoded.windows(2).all(|pair| pair[1] > pair[0])).then_some(decoded)
}

/// An entry as its line holds it.
pub(super) fn event_line(event: &Event) -> String {
    let mut line = Object::new();
    line.insert("type".into(), event.kind.as_str().into());
    line.insert("seq".into(), event.seq.into());
    line.insert("time".into(), number(event.time));
    line.insert("data".into(), event.data.clone());
    if let Some(sources) = &event.source_event_seqs {
        line.insert("sourceEventSeqs".into(), encode_ranges(sources));
    }
    match event.surface_op {
        Some(SurfaceOp::Append) => {
            line.insert("surfaceOp".into(), "append".into());
        }
        Some(SurfaceOp::Replace { start, end }) => {
            let mut op = Object::new();
            op.insert("op".into(), "replace".into());
            op.insert("start".into(), start.into());
            op.insert("end".into(), end.into());
            line.insert("surfaceOp".into(), Value::Object(op));
        }
        None => {}
    }
    if event.ignorable {
        line.insert("ignorable".into(), true.into());
    }
    ubume_json::stringify(&Value::Object(line))
}

fn has_exactly(record: &Object, keys: &[&str]) -> bool {
    record.len() == keys.len() && keys.iter().all(|key| record.contains_key(*key))
}

/// The entries of a packed run of answer pieces; `None` when the row is malformed.
fn expand_row(row: &Object, tag: &str) -> Option<Vec<Value>> {
    if !has_exactly(row, &["type", "seq0", "time0", "data"]) {
        return None;
    }
    let first = safe_count(row.get("seq0"))?;
    let mut time = safe_integer(row.get("time0"))?;
    let data = row.get("data")?.as_object()?;
    let tool = tag == "tool-call-chunks";
    let payload_key = if tool { "args" } else { "texts" };
    let named = tool && data.contains_key("name");
    let keys: &[&str] = match (tool, named) {
        (true, true) => &["turn", "step", "index", "id", "name", "dt", "args"],
        (true, false) => &["turn", "step", "index", "id", "dt", "args"],
        (false, _) => &["turn", "step", "index", "dt", "texts"],
    };
    let is_string = |key: &str| data.get(key).is_some_and(Value::is_string);
    if !has_exactly(data, keys)
        || (tool && !is_string("id"))
        || (named && !is_string("name"))
        || !["turn", "step", "index"]
            .iter()
            .all(|key| data[*key].is_number())
    {
        return None;
    }
    let payload = data.get(payload_key)?.as_array()?;
    let gaps = data.get("dt")?.as_array()?;
    if payload.is_empty()
        || !payload.iter().all(Value::is_string)
        || gaps.len() != payload.len() - 1
        || first.checked_add(gaps.len() as u64)? > MAX_SAFE_INTEGER as u64
    {
        return None;
    }
    let mut events = Vec::with_capacity(payload.len());
    for (index, piece) in payload.iter().enumerate() {
        if index > 0 {
            time = time.checked_add(safe_integer(gaps.get(index - 1))?)?;
            if time.unsigned_abs() > MAX_SAFE_INTEGER as u64 {
                return None;
            }
        }
        let mut chunk = Object::new();
        let kind = match tag {
            "text-chunks" => "text-delta",
            "reasoning-chunks" => "reasoning-delta",
            _ => "tool-call-delta",
        };
        chunk.insert("type".into(), kind.into());
        chunk.insert("index".into(), data["index"].clone());
        if tool {
            chunk.insert("id".into(), data["id"].clone());
            if named {
                chunk.insert("name".into(), data["name"].clone());
            }
            chunk.insert("argumentsDelta".into(), piece.clone());
        } else {
            chunk.insert("text".into(), piece.clone());
        }
        let mut body = Object::new();
        body.insert("turn".into(), data["turn"].clone());
        body.insert("step".into(), data["step"].clone());
        body.insert("chunk".into(), Value::Object(chunk));
        let mut event = Object::new();
        event.insert("type".into(), "assistant/chunk".into());
        event.insert("seq".into(), (first + index as u64).into());
        event.insert("time".into(), time.into());
        event.insert("data".into(), Value::Object(body));
        events.push(Value::Object(event));
    }
    Some(events)
}

/// Why one line could not be used.
enum LineError {
    /// Not an entry, as the reference judges it too.
    Unparsable,
    /// The reference could read it but this program cannot, so nothing may be dropped.
    Unreadable(String),
}

/// The entries one line stores.
fn decode_line(line: &[u8]) -> Result<Vec<Value>, LineError> {
    let text = String::from_utf8_lossy(line);
    let parsed = ubume_json::parse(&text).map_err(|error| {
        if ubume_json::validate(&text).is_ok() {
            LineError::Unreadable(error)
        } else {
            LineError::Unparsable
        }
    })?;
    let Value::Object(mut record) = parsed else {
        return Err(LineError::Unparsable);
    };
    if let Some(stored) = record.get("sourceEventSeqs") {
        let sources = safe_count(record.get("seq"))
            .and_then(|seq| decode_ranges(stored, seq))
            .ok_or(LineError::Unparsable)?;
        record.insert("sourceEventSeqs".into(), sources.into());
    }
    let tag = record.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(tag, "text-chunks" | "reasoning-chunks" | "tool-call-chunks") {
        return expand_row(&record, tag).ok_or(LineError::Unparsable);
    }
    if record.get("seq").is_some_and(Value::is_number) && safe_count(record.get("seq")).is_none() {
        return Err(LineError::Unparsable);
    }
    Ok(vec![Value::Object(record)])
}

/// Reads the lines after the header, keeping the entries up to the first fault.
#[derive(Default)]
pub(super) struct Scanner {
    pub events: Vec<Value>,
    /// The accepted lines themselves, so that a repair writes back exactly what was there.
    pub lines: Vec<Vec<u8>>,
    fragment: Vec<u8>,
    line_count: usize,
    fault: Option<String>,
}

impl Scanner {
    /// Takes the next text. Fails only when a fault is followed by the end of a turn, which
    /// means the damage is not at the end.
    pub fn write(&mut self, text: &[u8]) -> Result<(), String> {
        for part in text.split_inclusive(|&byte| byte == b'\n') {
            self.fragment.extend_from_slice(part);
            if self.fragment.last() == Some(&b'\n') {
                let mut line = std::mem::take(&mut self.fragment);
                line.pop();
                self.consume(line)?;
            }
        }
        Ok(())
    }

    /// Whether everything written so far was read.
    pub fn is_clean(&self) -> bool {
        self.fault.is_none() && self.fragment.is_empty()
    }

    fn consume(&mut self, line: Vec<u8>) -> Result<(), String> {
        self.line_count += 1;
        let number = self.line_count;
        let decoded = match decode_line(&line) {
            Ok(decoded) => decoded,
            Err(LineError::Unreadable(error)) => {
                return Err(format!(
                    "session log line {number} cannot be read by this program: {error}"
                ));
            }
            Err(LineError::Unparsable) => {
                self.fault.get_or_insert_with(|| {
                    format!("corrupt session log: unparsable committed event at line {number}")
                });
                return Ok(());
            }
        };
        let ends_turn = decoded
            .iter()
            .any(|event| event.get("type").and_then(Value::as_str) == Some("turn/end"));
        if let Some(fault) = &self.fault {
            return if ends_turn {
                Err(fault.clone())
            } else {
                Ok(())
            };
        }
        let start = self.events.len();
        for event in decoded {
            let expected = self.events.len();
            if safe_count(event.get("seq")) != Some(expected as u64) {
                let got = event.get("seq").map_or_else(|| "undefined".into(), display);
                self.events.truncate(start);
                let fault = format!(
                    "corrupt session log: seq gap in committed region at line {number} (expected {expected}, got {got})"
                );
                if ends_turn {
                    return Err(fault);
                }
                self.fault = Some(fault);
                return Ok(());
            }
            self.events.push(event);
        }
        self.lines.push(line);
        Ok(())
    }
}

/// A value as JavaScript shows it inside a message.
pub(super) fn display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => ubume_json::stringify(other),
    }
}
