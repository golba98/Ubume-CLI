//! The part of HTTP/1.1 the proxy reads and writes: what Node's parser does for the reference,
//! with everything refused that could be read in two ways.

use std::time::SystemTime;

use ubume_core::time::{Zone, civil};

/// Node's limit on a head: the target, the names and the values together stay below it.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Node's limit on the number of headers.
const MAX_HEADERS: usize = 1000;
/// The most one head may be on the wire, spaces and line ends included.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// The most a chunk size line may be.
const MAX_CHUNK_LINE: usize = 32;

/// The methods Node knows. It refuses a request with any other.
const METHODS: [&str; 35] = [
    "DELETE",
    "GET",
    "HEAD",
    "POST",
    "PUT",
    "CONNECT",
    "OPTIONS",
    "TRACE",
    "COPY",
    "LOCK",
    "MKCOL",
    "MOVE",
    "PROPFIND",
    "PROPPATCH",
    "SEARCH",
    "UNLOCK",
    "BIND",
    "REBIND",
    "UNBIND",
    "ACL",
    "REPORT",
    "MKACTIVITY",
    "CHECKOUT",
    "MERGE",
    "M-SEARCH",
    "NOTIFY",
    "SUBSCRIBE",
    "UNSUBSCRIBE",
    "PATCH",
    "PURGE",
    "MKCALENDAR",
    "LINK",
    "UNLINK",
    "SOURCE",
    "QUERY",
];

/// Headers of which Node keeps only the first.
const FIRST_ONLY: [&str; 18] = [
    "age",
    "authorization",
    "content-length",
    "content-type",
    "etag",
    "expires",
    "from",
    "host",
    "if-modified-since",
    "if-unmodified-since",
    "last-modified",
    "location",
    "max-forwards",
    "proxy-authorization",
    "referer",
    "retry-after",
    "server",
    "user-agent",
];

pub struct RequestLine {
    pub method: String,
    pub target: String,
}

pub struct ResponseLine {
    pub status: u16,
}

/// The first line and the headers of a message.
pub struct Head<L> {
    pub line: L,
    /// In the order received, names in lower case, values without surrounding blanks.
    headers: Vec<(String, Vec<u8>)>,
}

/// How a message says where its body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    None,
    Length(u64),
    Chunked,
}

impl<L> Head<L> {
    /// The value Node gives for `name`: the first, or all of them joined.
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        let mut values = self
            .headers
            .iter()
            .filter(|(found, _)| found == name)
            .map(|(_, value)| value.as_slice());
        let first = values.next()?.to_vec();
        if FIRST_ONLY.contains(&name) {
            return Some(first);
        }
        let between: &[u8] = if name == "cookie" { b"; " } else { b", " };
        Some(values.fold(first, |joined, value| [&joined, between, value].concat()))
    }

    /// The headers as Node's `headers` object holds them: one entry for each name where it
    /// first appeared, except that every `set-cookie` keeps its own.
    fn merged(&self) -> Vec<(&str, Vec<u8>)> {
        let mut merged: Vec<(&str, Vec<u8>)> = Vec::new();
        for (name, value) in &self.headers {
            if name == "set-cookie" {
                merged.push((name, value.clone()));
            } else if !merged.iter().any(|(found, _)| found == name) {
                merged.push((name, self.get(name).unwrap_or_default()));
            }
        }
        merged
    }

    /// Refuses a length that is repeated, is not a plain number or stands beside an
    /// encoding, and every encoding but `chunked` alone.
    pub fn framing(&self) -> Result<Framing, ()> {
        let all = |name: &str| {
            self.headers
                .iter()
                .filter(|(found, _)| found == name)
                .map(|(_, value)| value.as_slice())
                .collect::<Vec<_>>()
        };
        match (&all("content-length")[..], &all("transfer-encoding")[..]) {
            ([], []) => Ok(Framing::None),
            ([length], []) => {
                if length.is_empty() || !length.iter().all(u8::is_ascii_digit) {
                    return Err(());
                }
                std::str::from_utf8(length)
                    .ok()
                    .and_then(|length| length.parse().ok())
                    .map(Framing::Length)
                    .ok_or(())
            }
            ([], [encoding]) if encoding.eq_ignore_ascii_case(b"chunked") => Ok(Framing::Chunked),
            _ => Err(()),
        }
    }
}

/// Whether the comma-separated `value` names `token`.
pub fn has_token(value: Vec<u8>, token: &[u8]) -> bool {
    value
        .split(|byte| *byte == b',')
        .any(|found| found.trim_ascii().eq_ignore_ascii_case(token))
}

/// Node's test of an `Expect` header: `100-continue` as a word of its own.
pub fn expects_continue(value: Vec<u8>) -> bool {
    let value = value.to_ascii_lowercase();
    let word = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let wanted = b"100-continue";
    (0..value.len()).any(|at| {
        value[at..].starts_with(wanted)
            && !value[..at].last().is_some_and(word)
            && !value.get(at + wanted.len()).is_some_and(word)
    })
}

/// A name or method as RFC 9110 spells tokens.
fn is_token(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

/// The bytes llhttp takes in the host part of an address.
fn is_host_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~%!$&'()*+,;=:@[]".contains(&byte)
}

/// Whether Node would read `target`. For `CONNECT`, only a host and port: Node takes more,
/// and `new URL` would then look for the host somewhere in it.
fn is_target(method: &str, target: &[u8]) -> bool {
    // llhttp refuses `@@` in a host; no host or path needs it here.
    let doubled = target.windows(2).any(|pair| pair == b"@@");
    if target.is_empty() || doubled || !target.iter().all(u8::is_ascii_graphic) {
        return false;
    }
    if method == "CONNECT" {
        return target.iter().all(|byte| is_host_byte(*byte));
    }
    if target[0] == b'/' || target[0] == b'*' {
        return true;
    }
    let letters = target.iter().take_while(|byte| byte.is_ascii_alphabetic());
    let scheme = letters.count();
    let Some(rest) = target[scheme..].strip_prefix(b"://") else {
        return false;
    };
    scheme > 0
        && rest
            .iter()
            .find(|byte| !is_host_byte(**byte))
            .is_none_or(|byte| matches!(byte, b'/' | b'?'))
}

/// The lines of a head at the front of `buffer`, taken from it once all have arrived. A line
/// ends with CR LF; a CR or LF on its own is refused as soon as it shows.
fn head_lines(buffer: &mut Vec<u8>) -> Result<Option<Vec<Vec<u8>>>, ()> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (at, byte) in buffer.iter().enumerate() {
        let after_cr = at > 0 && buffer[at - 1] == b'\r';
        if (*byte == b'\n') != after_cr {
            return Err(());
        }
        if *byte == b'\n' {
            let line = &buffer[start..at - 1];
            start = at + 1;
            if line.is_empty() {
                buffer.drain(..start);
                return Ok(Some(lines));
            }
            lines.push(line.to_vec());
            if lines.len() > MAX_HEADERS + 1 {
                return Err(());
            }
        }
        if at >= MAX_HEAD_BYTES {
            return Err(());
        }
    }
    Ok(None)
}

/// The header lines; `counted` is what the first line adds to Node's limit.
fn headers(lines: &[Vec<u8>], mut counted: usize) -> Result<Vec<(String, Vec<u8>)>, ()> {
    let mut headers = Vec::with_capacity(lines.len());
    for line in lines {
        let colon = line.iter().position(|byte| *byte == b':').ok_or(())?;
        let (name, value) = (&line[..colon], &line[colon + 1..]);
        // A folded line begins with a blank and so has no name; a blank before the colon
        // makes no name either.
        if !is_token(name)
            || value
                .iter()
                .any(|byte| (*byte < b' ' && *byte != b'\t') || *byte == 0x7f)
        {
            return Err(());
        }
        let value = value.trim_ascii_start();
        counted += name.len() + value.len();
        if counted >= MAX_HEADER_BYTES {
            return Err(());
        }
        let name = String::from_utf8(name.to_ascii_lowercase()).map_err(|_| ())?;
        headers.push((name, value.trim_ascii_end().to_vec()));
    }
    Ok(headers)
}

/// Takes a request's head from the front of `buffer`. Only HTTP/1.1 is taken.
pub fn request_head(buffer: &mut Vec<u8>) -> Result<Option<Head<RequestLine>>, ()> {
    while buffer.starts_with(b"\r\n") {
        buffer.drain(..2);
    }
    let Some(lines) = head_lines(buffer)? else {
        return Ok(None);
    };
    let (first, rest) = lines.split_first().ok_or(())?;
    let mut parts = first.split(|byte| *byte == b' ');
    let (Some(method), Some(target), Some(b"HTTP/1.1"), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(());
    };
    let method = *METHODS
        .iter()
        .find(|known| known.as_bytes() == method)
        .ok_or(())?;
    if !is_target(method, target) {
        return Err(());
    }
    Ok(Some(Head {
        headers: headers(rest, target.len())?,
        line: RequestLine {
            method: method.to_string(),
            target: String::from_utf8(target.to_vec()).map_err(|_| ())?,
        },
    }))
}

/// Takes a server's answer head from the front of `buffer`.
pub fn response_head(buffer: &mut Vec<u8>) -> Result<Option<Head<ResponseLine>>, ()> {
    // What does not begin as an answer is not waited for.
    let begun = buffer.len().min(5);
    if buffer[..begun] != b"HTTP/"[..begun] {
        return Err(());
    }
    let Some(lines) = head_lines(buffer)? else {
        return Ok(None);
    };
    let (first, rest) = lines.split_first().ok_or(())?;
    let after = first
        .strip_prefix(b"HTTP/1.1 ")
        .or_else(|| first.strip_prefix(b"HTTP/1.0 "))
        .ok_or(())?;
    let (status, reason) = after.split_at_checked(3).ok_or(())?;
    if !status.iter().all(u8::is_ascii_digit) || !matches!(reason.first(), None | Some(b' ')) {
        return Err(());
    }
    let status = status
        .iter()
        .fold(0, |status, digit| status * 10 + u16::from(digit - b'0'));
    Ok(Some(Head {
        line: ResponseLine { status },
        headers: headers(rest, 0)?,
    }))
}

/// Reads a body out of the bytes of a connection.
pub struct Body {
    state: BodyState,
}

enum BodyState {
    Left(u64),
    ChunkSize,
    Chunk(u64),
    ChunkEnd,
    Trailers(usize),
    UntilClose,
    Done,
}

impl Body {
    pub fn new(framing: Framing) -> Body {
        Body {
            state: match framing {
                Framing::None | Framing::Length(0) => BodyState::Done,
                Framing::Length(length) => BodyState::Left(length),
                Framing::Chunked => BodyState::ChunkSize,
            },
        }
    }

    /// An answer that says nothing of its length ends with the connection.
    pub fn until_close() -> Body {
        Body {
            state: BodyState::UntilClose,
        }
    }

    pub fn done(&self) -> bool {
        matches!(self.state, BodyState::Done)
    }

    pub fn ends_with_the_connection(&self) -> bool {
        matches!(self.state, BodyState::UntilClose)
    }

    /// Takes what `buffer` holds of the body and returns it decoded. Chunk extensions are
    /// refused, and trailers are read and dropped.
    pub fn take(&mut self, buffer: &mut Vec<u8>) -> Result<Vec<u8>, ()> {
        let mut decoded = Vec::new();
        loop {
            match self.state {
                BodyState::Done => break,
                BodyState::UntilClose => {
                    decoded.append(buffer);
                    break;
                }
                BodyState::Left(left) | BodyState::Chunk(left) => {
                    let count = usize::try_from(left).map_or(buffer.len(), |l| l.min(buffer.len()));
                    decoded.extend(buffer.drain(..count));
                    let left = left - count as u64;
                    let chunked = matches!(self.state, BodyState::Chunk(_));
                    self.state = match (left, chunked) {
                        (0, true) => BodyState::ChunkEnd,
                        (0, false) => BodyState::Done,
                        (_, true) => BodyState::Chunk(left),
                        (_, false) => BodyState::Left(left),
                    };
                    if left > 0 {
                        break;
                    }
                }
                BodyState::ChunkEnd => {
                    if buffer.len() < 2 {
                        if buffer.first().is_some_and(|byte| *byte != b'\r') {
                            return Err(());
                        }
                        break;
                    }
                    if !buffer.starts_with(b"\r\n") {
                        return Err(());
                    }
                    buffer.drain(..2);
                    self.state = BodyState::ChunkSize;
                }
                BodyState::ChunkSize => {
                    let Some(line) = line(buffer, MAX_CHUNK_LINE)? else {
                        break;
                    };
                    // Node takes no blank after the size.
                    if line.is_empty() || !line.iter().all(u8::is_ascii_hexdigit) {
                        return Err(());
                    }
                    let size = std::str::from_utf8(&line)
                        .ok()
                        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
                        .ok_or(())?;
                    self.state = match size {
                        0 => BodyState::Trailers(0),
                        size => BodyState::Chunk(size),
                    };
                }
                BodyState::Trailers(seen) => {
                    let Some(line) = line(buffer, MAX_HEADER_BYTES - seen)? else {
                        break;
                    };
                    if line.is_empty() {
                        self.state = BodyState::Done;
                    } else {
                        headers(std::slice::from_ref(&line), 0)?;
                        self.state = BodyState::Trailers(seen + line.len());
                    }
                }
            }
        }
        Ok(decoded)
    }
}

/// Takes one CR LF line of at most `limit` bytes; `None` until it has arrived.
fn line(buffer: &mut Vec<u8>, limit: usize) -> Result<Option<Vec<u8>>, ()> {
    let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else {
        return if buffer.len() > limit {
            Err(())
        } else {
            Ok(None)
        };
    };
    if end == 0 || end > limit || buffer[end - 1] != b'\r' {
        return Err(());
    }
    let mut line: Vec<u8> = buffer.drain(..=end).collect();
    line.truncate(end - 1);
    if line.contains(&b'\r') {
        return Err(());
    }
    Ok(Some(line))
}

pub fn push_chunk(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(format!("{:x}\r\n", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
}

fn push_header(out: &mut Vec<u8>, name: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b": ");
    out.extend_from_slice(value);
    out.extend_from_slice(b"\r\n");
}

fn start(line: &str) -> Vec<u8> {
    format!("{line}\r\n").into_bytes()
}

/// The head of a plain request as the server gets it: the client's headers without those
/// meant for the proxy, the address's host, and what Node's client adds.
pub fn forwarded_head(head: &Head<RequestLine>, authority: &str, path: &str) -> Vec<u8> {
    let method = head.line.method.as_str();
    let mut out = start(&format!("{method} {path} HTTP/1.1"));
    let mut host = false;
    for (name, value) in head.merged() {
        match name {
            "proxy-authorization" | "proxy-connection" => {}
            "host" => {
                host = true;
                push_header(&mut out, name, authority.as_bytes());
            }
            _ => push_header(&mut out, name, &value),
        }
    }
    if !host {
        push_header(&mut out, "host", authority.as_bytes());
    }
    if head.get("connection").is_none() {
        push_header(&mut out, "Connection", b"close");
    }
    let without_body = ["GET", "HEAD", "DELETE", "OPTIONS", "TRACE"].contains(&method);
    if !without_body && head.framing() == Ok(Framing::None) {
        push_header(&mut out, "Content-Length", b"0");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// The head of a socket upgrade: the client's headers, `Host` included, without `proxy-*`.
pub fn upgrade_head(head: &Head<RequestLine>, path: &str) -> Vec<u8> {
    let mut out = start(&format!("{} {path} HTTP/1.1", head.line.method));
    let mut seen: Vec<&str> = Vec::new();
    for (name, _) in &head.headers {
        if !name.starts_with("proxy-") && !seen.contains(&name.as_str()) {
            seen.push(name);
            push_header(&mut out, name, &head.get(name).unwrap_or_default());
        }
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// A server's head as the client gets it.
pub struct Relayed {
    pub bytes: Vec<u8>,
    /// Whether the body is to be sent in chunks.
    pub chunked: bool,
    /// Whether the connection ends after this answer.
    pub closes: bool,
}

pub fn relayed_head(head: &Head<ResponseLine>, bodiless: bool, close: bool) -> Relayed {
    let status = head.line.status;
    let mut bytes = start(&format!("HTTP/1.1 {status} {}", reason(status)));
    for (name, value) in head.merged() {
        push_header(&mut bytes, name, &value);
    }
    if head.get("date").is_none() {
        push_header(&mut bytes, "Date", date().as_bytes());
    }
    let connection = head.get("connection");
    if connection.is_none() {
        push_connection(&mut bytes, close);
    }
    let length = head.get("content-length").is_some();
    let encoded = head.get("transfer-encoding").is_some();
    if !bodiless && !length && !encoded {
        push_header(&mut bytes, "Transfer-Encoding", b"chunked");
    }
    bytes.extend_from_slice(b"\r\n");
    Relayed {
        bytes,
        chunked: !bodiless && !length,
        closes: close || connection.is_some_and(|value| has_token(value, b"close")),
    }
}

fn push_connection(out: &mut Vec<u8>, close: bool) {
    if close {
        push_header(out, "Connection", b"close");
    } else {
        push_header(out, "Connection", b"keep-alive");
        push_header(out, "Keep-Alive", b"timeout=5");
    }
}

/// An answer of the proxy's own, written as Node writes one: `extra` headers, then `text` in
/// one chunk.
pub fn own_response(
    status: u16,
    extra: &str,
    text: &str,
    close: bool,
    head_request: bool,
) -> Vec<u8> {
    let mut out = start(&format!("HTTP/1.1 {status} {}", reason(status)));
    out.extend_from_slice(extra.as_bytes());
    push_header(&mut out, "Date", date().as_bytes());
    push_connection(&mut out, close);
    if !head_request {
        push_header(&mut out, "Transfer-Encoding", b"chunked");
    }
    out.extend_from_slice(b"\r\n");
    if !head_request {
        if !text.is_empty() {
            push_chunk(&mut out, text.as_bytes());
        }
        out.extend_from_slice(b"0\r\n\r\n");
    }
    out
}

/// The answer to a request without a `Host`, which Node gives before the proxy sees it.
pub fn no_host_response(head_request: bool) -> Vec<u8> {
    let mut out = start("HTTP/1.1 400 Bad Request");
    push_header(&mut out, "Connection", b"close");
    push_header(&mut out, "Date", date().as_bytes());
    if !head_request {
        push_header(&mut out, "Transfer-Encoding", b"chunked");
    }
    out.extend_from_slice(if head_request {
        b"\r\n"
    } else {
        b"\r\n0\r\n\r\n"
    });
    out
}

/// The time as a `Date` header writes it.
fn date() -> String {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |since| since.as_millis() as f64);
    let Some(time) = civil(now, Zone::UTC) else {
        return String::new();
    };
    let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][time.weekday as usize % 7];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(time.month as usize).saturating_sub(1) % 12];
    format!(
        "{day}, {:02} {month} {} {:02}:{:02}:{:02} GMT",
        time.day, time.year, time.hour, time.minute, time.second
    )
}

/// Node's words for a status; the server's own are not passed on.
fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a Teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        509 => "Bandwidth Limit Exceeded",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => "unknown",
    }
}
