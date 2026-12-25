//! Synchronous HTTP facade. The async runtime never leaks past this module.
//!
//! Callers are ordinary threads: [`HttpClient::send`] blocks until the response head arrives
//! and the body is then read with blocking calls. One background thread drives every
//! connection. Errors carry the names, codes and messages the reference's `fetch` reports,
//! because some of them reach the user.

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use ubume_json::Value;

use crate::cancel::{CallbackId, CancelToken};

/// Installs the process-wide TLS provider once. Call before building any client.
///
/// The `ring` provider is used because it builds with a plain C compiler on every
/// target, including the Windows cross build; the aws-lc provider needs CMake and NASM.
pub fn ensure_tls_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        #[allow(deprecated)] // Deprecated only for lacking post-quantum key exchange.
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
}

/// What went wrong with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpErrorKind {
    /// The request's time limit passed, before the head or during the body.
    Timeout,
    /// The caller cancelled.
    Aborted,
    /// The server refused the connection or could not be reached.
    Connect,
    /// The host name did not resolve.
    Dns,
    /// The connection closed before the response was complete.
    Closed,
    /// The TLS handshake failed.
    Tls,
    /// The URL is not one a request can be sent to.
    InvalidUrl,
    /// The server's answer was not HTTP.
    Protocol,
    /// The body was not what the caller asked to read it as.
    Decode,
    /// Anything else.
    Other,
}

/// A failed request, described as the reference's `fetch` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError {
    pub kind: HttpErrorKind,
    /// The error code, such as `ECONNREFUSED`, when the reference reports one.
    pub code: Option<String>,
    /// The reference's `error.message`.
    pub message: String,
}

const VERBOSE_HINT: &str =
    "For more information, pass `verbose: true` in the second argument to fetch()";

impl HttpError {
    fn new(kind: HttpErrorKind, code: Option<&str>, message: impl Into<String>) -> HttpError {
        HttpError {
            kind,
            code: code.map(str::to_string),
            message: message.into(),
        }
    }

    /// The time limit passed.
    pub fn timeout() -> HttpError {
        HttpError::new(HttpErrorKind::Timeout, None, "The operation timed out.")
    }

    /// The caller cancelled.
    pub fn aborted() -> HttpError {
        HttpError::new(HttpErrorKind::Aborted, None, "The operation was aborted.")
    }

    /// The server refused the connection.
    pub fn connection_refused() -> HttpError {
        HttpError::new(
            HttpErrorKind::Connect,
            Some("ECONNREFUSED"),
            "ECONNREFUSED: Unable to connect. Is the computer able to access the url?",
        )
    }

    /// The host name did not resolve.
    pub fn host_not_found(host: &str) -> HttpError {
        HttpError::new(
            HttpErrorKind::Dns,
            Some("ENOTFOUND"),
            format!("getaddrinfo ENOTFOUND {host}"),
        )
    }

    /// The connection closed before the response was complete.
    pub fn connection_closed() -> HttpError {
        HttpError::new(
            HttpErrorKind::Closed,
            Some("ECONNRESET"),
            format!("ECONNRESET: The socket connection was closed unexpectedly. {VERBOSE_HINT}"),
        )
    }

    /// Any other failure, with its own message.
    pub fn other(message: impl Into<String>) -> HttpError {
        HttpError::new(HttpErrorKind::Other, None, message)
    }

    /// The reference's `error.name`: `TimeoutError`, `AbortError`, `SyntaxError`, `TypeError`
    /// or plain `Error`.
    pub fn name(&self) -> &'static str {
        match self.kind {
            HttpErrorKind::Timeout => "TimeoutError",
            HttpErrorKind::Aborted => "AbortError",
            HttpErrorKind::Decode => "SyntaxError",
            HttpErrorKind::Other => "Error",
            _ => "TypeError",
        }
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == HttpErrorKind::Timeout
    }

    pub fn is_aborted(&self) -> bool {
        self.kind == HttpErrorKind::Aborted
    }

    /// The reference's `String(error)`: the name, the code in brackets where the reference
    /// prints one, and the message.
    pub fn to_js_string(&self) -> String {
        match (&self.code, self.kind) {
            (Some(code), HttpErrorKind::InvalidUrl) => {
                format!("{} [{code}]: {}", self.name(), self.message)
            }
            _ => format!("{}: {}", self.name(), self.message),
        }
    }
}

impl std::fmt::Display for HttpError {
    /// Writes the message alone, like the reference's `error.message`.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl StdError for HttpError {}

/// A request to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    /// Header names and values in the order given.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// A limit on the whole exchange, head and body, counted from the send: the reference's
    /// `AbortSignal.timeout`.
    pub timeout: Option<Duration>,
    /// Whether a redirect is followed. If not, the 3xx answer itself is the response.
    pub follow_redirects: bool,
}

impl Request {
    pub fn new(method: &str, url: &str) -> Request {
        Request {
            method: method.to_string(),
            url: url.to_string(),
            headers: Vec::new(),
            body: None,
            timeout: None,
            follow_redirects: true,
        }
    }

    pub fn get(url: &str) -> Request {
        Request::new("GET", url)
    }

    pub fn post(url: &str) -> Request {
        Request::new("POST", url)
    }

    /// Adds a header. No header is added on the caller's behalf: a body gets no content type
    /// unless one is given here, as with the reference's `fetch`.
    pub fn header(mut self, name: &str, value: &str) -> Request {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Request {
        self.body = Some(body.into());
        self
    }

    pub fn timeout(mut self, limit: Duration) -> Request {
        self.timeout = Some(limit);
        self
    }

    /// Returns a redirect as the response instead of following it: the reference's
    /// `redirect: "manual"`. For requests that only the named server may answer.
    pub fn manual_redirect(mut self) -> Request {
        self.follow_redirects = false;
        self
    }

    /// The first header with this name, compared without regard to case.
    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body as text, for tests and fakes that inspect what was sent.
    pub fn body_text(&self) -> String {
        self.body
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default()
    }
}

type Chunk = Result<Vec<u8>, HttpError>;

enum Body {
    /// Chunks arriving from the connection thread; the channel closing is the end of the body.
    Live(mpsc::Receiver<Chunk>),
    /// Chunks prepared in advance, for tests and fakes.
    Canned(VecDeque<Chunk>),
    Done,
}

/// A response whose head has arrived. The body is read by the caller, in pieces or whole.
pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    body: Body,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Response")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish()
    }
}

impl Response {
    /// A prepared response with an empty body, for tests and fake clients.
    pub fn new(status: u16) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: Body::Canned(VecDeque::new()),
        }
    }

    /// A prepared 200 response carrying `value` as JSON.
    pub fn json_value(value: &Value) -> Response {
        Response::new(200)
            .with_header("content-type", "application/json")
            .with_body(ubume_json::stringify(value))
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Response {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Appends one piece to a prepared body.
    pub fn with_body(mut self, bytes: impl Into<Vec<u8>>) -> Response {
        if let Body::Canned(chunks) = &mut self.body {
            chunks.push_back(Ok(bytes.into()));
        }
        self
    }

    /// Makes a prepared body fail with `error` after the pieces added so far.
    pub fn with_body_error(mut self, error: HttpError) -> Response {
        if let Body::Canned(chunks) = &mut self.body {
            chunks.push_back(Err(error));
        }
        self
    }

    /// Whether the status is in the 200s.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The value of a header, compared without regard to case; several headers of one name
    /// are joined with `", "` as the reference's `headers.get` does.
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    }

    /// Every header, names in lower case when they came from the network.
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// The next piece of the body, or `None` at its end. Blocks until one arrives. After an
    /// error the body is over.
    pub fn chunk(&mut self) -> Result<Option<Vec<u8>>, HttpError> {
        let next = match &mut self.body {
            Body::Live(receiver) => receiver.blocking_recv(),
            Body::Canned(chunks) => chunks.pop_front(),
            Body::Done => None,
        };
        match next {
            Some(Ok(bytes)) => Ok(Some(bytes)),
            Some(Err(error)) => {
                self.body = Body::Done;
                Err(error)
            }
            None => {
                self.body = Body::Done;
                Ok(None)
            }
        }
    }

    /// The whole body.
    pub fn bytes(mut self) -> Result<Vec<u8>, HttpError> {
        let mut all = Vec::new();
        while let Some(piece) = self.chunk()? {
            all.extend_from_slice(&piece);
        }
        Ok(all)
    }

    /// The whole body as text: UTF-8 with invalid bytes replaced and a leading byte-order
    /// mark removed, as the reference's `response.text()` gives it.
    pub fn text(self) -> Result<String, HttpError> {
        let bytes = self.bytes()?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// The whole body parsed as JSON. A body that is not JSON is a `SyntaxError` carrying
    /// the reference engine's message, `JSON Parse error: ` prefix included.
    ///
    /// A body of no bytes at all is not parsed. The reference's runtime gives `null` for it,
    /// except on a status that never carries a body (204, 205, 304), where it is a
    /// `SyntaxError` reading `Unexpected end of JSON input`.
    pub fn json(self) -> Result<Value, HttpError> {
        let status = self.status;
        let bytes = self.bytes()?;
        if bytes.is_empty() {
            return if matches!(status, 204 | 205 | 304) {
                Err(HttpError::new(
                    HttpErrorKind::Decode,
                    None,
                    "Unexpected end of JSON input".to_string(),
                ))
            } else {
                Ok(Value::Null)
            };
        }
        let text = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        ubume_json::parse(&String::from_utf8_lossy(text))
            .map_err(|error| HttpError::new(HttpErrorKind::Decode, None, error))
    }
}

/// Something that can send requests: the system client, or a fake in tests.
pub trait HttpClient: Send + Sync {
    /// Sends `request` and blocks until the response head arrives. `cancel` stops the
    /// exchange at any point, including while the body is being read.
    fn send(&self, request: Request, cancel: &CancelToken) -> Result<Response, HttpError>;
}

impl<F> HttpClient for F
where
    F: Fn(Request, &CancelToken) -> Result<Response, HttpError> + Send + Sync,
{
    fn send(&self, request: Request, cancel: &CancelToken) -> Result<Response, HttpError> {
        self(request, cancel)
    }
}

/// The real client: HTTP/1.1 and HTTP/2 over the network, with the system's trusted roots,
/// proxy settings from the environment, and up to twenty redirects followed unless the request
/// says otherwise.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemHttp;

fn runtime() -> Result<&'static tokio::runtime::Handle, HttpError> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Handle, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("The HTTP runtime could not start: {error}"))?;
            let handle = runtime.handle().clone();
            std::thread::Builder::new()
                .name("ubume-http".to_string())
                .spawn(move || runtime.block_on(std::future::pending::<()>()))
                .map_err(|error| format!("The HTTP thread could not start: {error}"))?;
            Ok(handle)
        })
        .as_ref()
        .map_err(|message| HttpError::other(message.clone()))
}

/// The shared client. Following redirects is a property of the client, so there are two.
fn client(follow_redirects: bool) -> Result<&'static reqwest::Client, HttpError> {
    static FOLLOWING: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    static MANUAL: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    let (slot, policy) = if follow_redirects {
        (&FOLLOWING, reqwest::redirect::Policy::limited(20))
    } else {
        (&MANUAL, reqwest::redirect::Policy::none())
    };
    slot.get_or_init(|| {
        ensure_tls_provider();
        reqwest::Client::builder()
            .redirect(policy)
            .user_agent(concat!("ubume/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| format!("The HTTP client could not start: {error}"))
    })
    .as_ref()
    .map_err(|message| HttpError::other(message.clone()))
}

/// The messages of an error and of everything that caused it, outermost first.
fn chain(error: &(dyn StdError + 'static)) -> Vec<String> {
    let mut messages = vec![error.to_string()];
    let mut source = error.source();
    while let Some(inner) = source {
        messages.push(inner.to_string());
        source = inner.source();
    }
    messages
}

/// The operating-system error at the bottom of a failure, if there is one.
fn io_kind(error: &(dyn StdError + 'static)) -> Option<std::io::ErrorKind> {
    let mut current = Some(error);
    let mut found = None;
    while let Some(inner) = current {
        if let Some(io) = inner.downcast_ref::<std::io::Error>() {
            found = Some(io.kind());
        }
        current = inner.source();
    }
    found
}

/// Describes a transport failure the way the reference's `fetch` does.
fn describe(error: &reqwest::Error, url: &reqwest::Url) -> HttpError {
    use std::io::ErrorKind;
    let messages = chain(error);
    let mentions = |needle: &str| {
        messages
            .iter()
            .any(|message| message.to_lowercase().contains(needle))
    };
    let kind = io_kind(error);
    if error.is_timeout() || kind == Some(ErrorKind::TimedOut) {
        return HttpError::timeout();
    }
    if mentions("dns error") || mentions("failed to lookup address") {
        return HttpError::host_not_found(url.host_str().unwrap_or_default());
    }
    if kind == Some(ErrorKind::ConnectionRefused) {
        return HttpError::connection_refused();
    }
    if mentions("certificate") || mentions("tls") || mentions("handshake") {
        return HttpError::new(
            HttpErrorKind::Tls,
            Some("EPROTO"),
            "EPROTO: The TLS handshake failed. Does the server speak TLS on this port?",
        );
    }
    let closed = matches!(
        kind,
        Some(
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
        )
    );
    if closed
        || mentions("connection closed")
        || mentions("incomplete message")
        || mentions("end of file")
    {
        return HttpError::connection_closed();
    }
    if mentions("invalid http") {
        return HttpError::new(
            HttpErrorKind::Protocol,
            Some("Malformed_HTTP_Response"),
            format!("Malformed_HTTP_Response fetching \"{url}\". {VERBOSE_HINT}"),
        );
    }
    let kind = if error.is_connect() {
        HttpErrorKind::Connect
    } else {
        HttpErrorKind::Other
    };
    HttpError::new(kind, None, messages.join(": "))
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

/// Tells an exchange that its caller cancelled. The callback on the caller's token is taken back
/// when the exchange is over, so that a token that outlives many requests does not collect them.
struct Cancellation {
    cancel: CancelToken,
    id: CallbackId,
    cancelled: Arc<Notify>,
}

impl Cancellation {
    fn of(cancel: &CancelToken) -> Cancellation {
        let cancelled = Arc::new(Notify::new());
        let notify = Arc::clone(&cancelled);
        Cancellation {
            cancel: cancel.clone(),
            id: cancel.on_cancel(move || notify.notify_one()),
            cancelled,
        }
    }
}

impl Drop for Cancellation {
    fn drop(&mut self) {
        self.cancel.remove(self.id);
    }
}

/// Runs one exchange on the connection thread: sends the head back, then feeds body pieces
/// until the body ends, the limit passes, the caller cancels, or the caller stops reading.
async fn drive(
    client: &'static reqwest::Client,
    request: reqwest::Request,
    url: reqwest::Url,
    deadline: Option<Instant>,
    cancellation: Cancellation,
    head: oneshot::Sender<Result<Head, HttpError>>,
    chunks: mpsc::Sender<Chunk>,
) {
    let stop = async {
        let limit = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = cancellation.cancelled.notified() => HttpError::aborted(),
            () = limit => HttpError::timeout(),
        }
    };
    tokio::pin!(stop);
    let sent = tokio::select! {
        result = client.execute(request) => result.map_err(|error| describe(&error, &url)),
        error = &mut stop => Err(error),
    };
    let mut response = match sent {
        Ok(response) => response,
        Err(error) => {
            let _ = head.send(Err(error));
            return;
        }
    };
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    if head
        .send(Ok(Head {
            status: response.status().as_u16(),
            headers,
        }))
        .is_err()
    {
        return;
    }
    loop {
        let next = tokio::select! {
            piece = response.chunk() => piece.map_err(|error| describe(&error, &url)),
            error = &mut stop => Err(error),
            () = chunks.closed() => return,
        };
        let item = match next {
            Ok(Some(bytes)) => Ok(bytes.to_vec()),
            Ok(None) => return,
            Err(error) => Err(error),
        };
        let last = item.is_err();
        if chunks.send(item).await.is_err() || last {
            return;
        }
    }
}

impl HttpClient for SystemHttp {
    fn send(&self, request: Request, cancel: &CancelToken) -> Result<Response, HttpError> {
        if cancel.is_cancelled() {
            return Err(HttpError::aborted());
        }
        let url = reqwest::Url::parse(&request.url).map_err(|_| {
            HttpError::new(
                HttpErrorKind::InvalidUrl,
                Some("ERR_INVALID_URL"),
                "fetch() URL is invalid",
            )
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(HttpError::new(
                HttpErrorKind::InvalidUrl,
                Some("ERR_INVALID_ARG_VALUE"),
                "protocol must be http:, https: or s3:",
            ));
        }
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|_| HttpError::other(format!("Method is invalid: {}", request.method)))?;
        let handle = runtime()?;
        let client = client(request.follow_redirects)?;
        let mut built = reqwest::Request::new(method, url.clone());
        for (name, value) in &request.headers {
            let header = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| HttpError::other(format!("Header name is invalid: {name}")))?;
            let value = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| HttpError::other(format!("Header value is invalid for {name}")))?;
            built.headers_mut().append(header, value);
        }
        if let Some(body) = request.body {
            *built.body_mut() = Some(body.into());
        }
        let deadline = request.timeout.map(|limit| Instant::now() + limit);
        let (head_sender, head_receiver) = oneshot::channel();
        let (chunk_sender, chunk_receiver) = mpsc::channel(8);
        handle.spawn(drive(
            client,
            built,
            url,
            deadline,
            Cancellation::of(cancel),
            head_sender,
            chunk_sender,
        ));
        let head = head_receiver
            .blocking_recv()
            .map_err(|_| HttpError::connection_closed())??;
        Ok(Response {
            status: head.status,
            headers: head.headers,
            body: Body::Live(chunk_receiver),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    use super::*;

    /// What the reference's runtime gives for `response.json()` on these bodies, measured
    /// against a raw socket server (Bun 1.4.5).
    #[test]
    fn a_body_of_no_bytes_is_null_unless_the_status_never_has_a_body() {
        for status in [200, 404, 500] {
            assert_eq!(Response::new(status).json().unwrap(), Value::Null);
            assert_eq!(
                Response::new(status).with_body("").json().unwrap(),
                Value::Null
            );
        }
        for status in [204, 205, 304] {
            let error = Response::new(status).json().unwrap_err();
            assert_eq!(error.name(), "SyntaxError");
            assert_eq!(error.message, "Unexpected end of JSON input");
        }
        // A body with bytes in it is parsed, after one leading byte-order mark is removed.
        for body in [&b" "[..], &[0xef, 0xbb, 0xbf]] {
            let error = Response::new(200).with_body(body).json().unwrap_err();
            assert_eq!(error.message, "JSON Parse error: Unexpected EOF");
        }
        let marked = Response::new(200).with_body(&b"\xef\xbb\xbf{}"[..]);
        assert_eq!(ubume_json::stringify(&marked.json().unwrap()), "{}");
        let twice = Response::new(200).with_body(&b"\xef\xbb\xbf\xef\xbb\xbf1"[..]);
        assert_eq!(
            twice.json().unwrap_err().message,
            "JSON Parse error: Unrecognized token '\u{feff}'"
        );
        let invalid = Response::new(200).with_body(&b"\"\xff\""[..]);
        assert_eq!(
            ubume_json::stringify(&invalid.json().unwrap()),
            "\"\u{fffd}\""
        );
    }

    /// Serves each accepted connection with `serve` on its own thread and returns the base URL.
    /// A server here answers one request per connection and then closes it, so its complete
    /// responses say `Connection: close`: otherwise the client may reuse a connection the
    /// server has already closed, and the next request fails now and then.
    fn server(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let serve = Arc::new(serve);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let serve = Arc::clone(&serve);
                thread::spawn(move || serve(stream));
            }
        });
        format!("http://{address}")
    }

    /// Reads a request up to the end of its head plus `Content-Length` bytes of body.
    fn read_request(stream: &mut TcpStream) -> String {
        let mut seen = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(&seen).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text
                    .lines()
                    .find_map(|line| {
                        let line = line.to_lowercase();
                        line.strip_prefix("content-length:")
                            .map(|value| value.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0usize);
                if seen.len() >= end + 4 + length {
                    return text;
                }
            }
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&seen).into_owned(),
                Ok(count) => seen.extend_from_slice(&buffer[..count]),
            }
        }
    }

    fn send(request: Request) -> Result<Response, HttpError> {
        SystemHttp.send(request, &CancelToken::new())
    }

    #[test]
    fn a_request_arrives_as_written_and_the_response_is_read() {
        let base = server(|mut stream| {
            let request = read_request(&mut stream);
            let body = request.replace('\r', "");
            let head = format!(
                "HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Length: {}\r\nX-Kind: a\r\nX-Kind: b\r\nContent-Type: text/plain\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
        });
        let response = send(
            Request::post(&format!("{base}/v1/messages?x=1"))
                .header("X-Api-Key", "secret")
                .header("content-type", "application/json")
                .body("{\"a\":1}"),
        )
        .unwrap();
        assert_eq!(response.status, 201);
        assert!(response.ok());
        assert_eq!(response.header("x-kind").as_deref(), Some("a, b"));
        assert_eq!(
            response.header("Content-Type").as_deref(),
            Some("text/plain")
        );
        assert_eq!(response.header("missing"), None);
        let echoed = response.text().unwrap();
        assert!(
            echoed.starts_with("POST /v1/messages?x=1 HTTP/1.1\n"),
            "{echoed}"
        );
        assert!(echoed.contains("x-api-key: secret\n"), "{echoed}");
        assert!(
            echoed.contains("content-type: application/json\n"),
            "{echoed}"
        );
        assert!(echoed.contains("content-length: 7\n"), "{echoed}");
        assert!(echoed.ends_with("\n\n{\"a\":1}"), "{echoed}");
    }

    #[test]
    fn a_body_gets_no_content_type_unless_one_is_given() {
        let base = server(|mut stream| {
            let request = read_request(&mut stream).to_lowercase();
            let answer = if request.contains("content-type") {
                "typed"
            } else {
                "plain"
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
        });
        assert_eq!(
            send(Request::post(&base).body("{}"))
                .unwrap()
                .text()
                .unwrap(),
            "plain"
        );
    }

    #[test]
    fn text_drops_a_byte_order_mark_and_replaces_bad_bytes() {
        let base = server(|mut stream| {
            read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 8\r\n\r\n\xef\xbb\xbfa\xffb\xc3(")
                .unwrap();
        });
        assert_eq!(
            send(Request::get(&base)).unwrap().text().unwrap(),
            "a\u{fffd}b\u{fffd}("
        );
    }

    #[test]
    fn json_is_parsed_and_a_bad_body_is_a_syntax_error() {
        let base = server(|mut stream| {
            let request = read_request(&mut stream);
            let body = if request.starts_with("GET /good") {
                "{\"models\":[1,2.5,\"x\"]}"
            } else {
                "ok"
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
        });
        let value = send(Request::get(&format!("{base}/good")))
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(ubume_json::stringify(&value), "{\"models\":[1,2.5,\"x\"]}");
        let error = send(Request::get(&format!("{base}/bad")))
            .unwrap()
            .json()
            .unwrap_err();
        assert_eq!(error.name(), "SyntaxError");
        assert!(
            error.message.starts_with("JSON Parse error: "),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_streamed_body_arrives_piece_by_piece() {
        let base = server(|mut stream| {
            read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            for piece in ["data: one\n\n", "data: two\n\n", "data: three\n\n"] {
                write!(stream, "{:x}\r\n{piece}\r\n", piece.len()).unwrap();
                stream.flush().unwrap();
                thread::sleep(Duration::from_millis(60));
            }
            stream.write_all(b"0\r\n\r\n").unwrap();
        });
        let mut response = send(Request::get(&base)).unwrap();
        let mut pieces = Vec::new();
        while let Some(piece) = response.chunk().unwrap() {
            pieces.push(String::from_utf8(piece).unwrap());
        }
        assert!(pieces.len() >= 2, "the body was not streamed: {pieces:?}");
        assert_eq!(pieces.concat(), "data: one\n\ndata: two\n\ndata: three\n\n");
        assert_eq!(response.chunk().unwrap(), None);
    }

    #[test]
    fn the_time_limit_covers_the_head_and_the_body() {
        let base = server(|mut stream| {
            let request = read_request(&mut stream);
            if request.starts_with("GET /slow-body") {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart")
                    .unwrap();
                stream.flush().unwrap();
            }
            thread::sleep(Duration::from_secs(5));
        });
        let limit = Duration::from_millis(200);
        let error = send(Request::get(&format!("{base}/slow-head")).timeout(limit)).unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::Timeout);
        assert_eq!(
            error.to_js_string(),
            "TimeoutError: The operation timed out."
        );

        let mut response = send(Request::get(&format!("{base}/slow-body")).timeout(limit)).unwrap();
        assert_eq!(response.chunk().unwrap().as_deref(), Some(&b"part"[..]));
        let error = response.chunk().unwrap_err();
        assert!(error.is_timeout(), "{error:?}");
        assert_eq!(
            response.chunk().unwrap(),
            None,
            "the body is over after an error"
        );
    }

    #[test]
    fn cancelling_stops_a_request_and_a_body() {
        let base = server(|mut stream| {
            let request = read_request(&mut stream);
            if request.starts_with("GET /body") {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart")
                    .unwrap();
                stream.flush().unwrap();
            }
            thread::sleep(Duration::from_secs(5));
        });
        let cancel = CancelToken::new();
        let later = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            later.cancel();
        });
        let error = SystemHttp
            .send(Request::get(&format!("{base}/head")), &cancel)
            .unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::Aborted);
        assert_eq!(
            error.to_js_string(),
            "AbortError: The operation was aborted."
        );
        let again = SystemHttp.send(Request::get(&base), &cancel).unwrap_err();
        assert!(again.is_aborted(), "a cancelled token sends nothing");

        let cancel = CancelToken::new();
        let mut response = SystemHttp
            .send(Request::get(&format!("{base}/body")), &cancel)
            .unwrap();
        assert_eq!(response.chunk().unwrap().as_deref(), Some(&b"part"[..]));
        cancel.cancel();
        assert!(response.chunk().unwrap_err().is_aborted());
    }

    #[test]
    fn connection_failures_read_like_the_reference() {
        // A port that was just released refuses connections.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = send(Request::get(&format!("http://127.0.0.1:{port}/x"))).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("ECONNREFUSED"));
        assert_eq!(error.name(), "TypeError");
        assert_eq!(
            error.message,
            "ECONNREFUSED: Unable to connect. Is the computer able to access the url?"
        );

        let base = server(|mut stream| {
            let request = read_request(&mut stream);
            if request.starts_with("GET /short") {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial")
                    .unwrap();
            }
        });
        let closed = "ECONNRESET: The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()";
        let error = send(Request::get(&format!("{base}/drop"))).unwrap_err();
        assert_eq!(
            (error.code.as_deref(), error.message.as_str()),
            (Some("ECONNRESET"), closed)
        );
        let error = send(Request::get(&format!("{base}/short")))
            .unwrap()
            .text()
            .unwrap_err();
        assert_eq!(
            (error.code.as_deref(), error.message.as_str()),
            (Some("ECONNRESET"), closed)
        );
    }

    #[test]
    fn urls_that_cannot_be_requested_are_refused_before_any_network_use() {
        let error = send(Request::get("not a url")).unwrap_err();
        assert_eq!(
            error.to_js_string(),
            "TypeError [ERR_INVALID_URL]: fetch() URL is invalid"
        );
        let error = send(Request::get("ftp://example.com/x")).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("ERR_INVALID_ARG_VALUE"));
        assert_eq!(error.message, "protocol must be http:, https: or s3:");
    }

    fn redirecting_server() -> String {
        server(|mut stream| {
            let request = read_request(&mut stream);
            let answer: &[u8] = if request.starts_with("GET /start") {
                b"HTTP/1.1 302 Found\r\nLocation: /end\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\ndone"
            };
            stream.write_all(answer).unwrap();
        })
    }

    #[test]
    fn redirects_are_followed_unless_the_request_handles_them() {
        let base = redirecting_server();
        let start = Request::get(&format!("{base}/start"));
        assert_eq!(send(start.clone()).unwrap().text().unwrap(), "done");
        let response = send(start.manual_redirect()).unwrap();
        assert_eq!((response.status, response.ok()), (302, false));
        assert_eq!(response.header("location").as_deref(), Some("/end"));
    }

    #[test]
    fn a_finished_request_leaves_nothing_on_its_cancel_token() {
        let base = redirecting_server();
        let cancel = CancelToken::new();
        for _ in 0..3 {
            let response = SystemHttp.send(Request::get(&base), &cancel).unwrap();
            assert_eq!(response.text().unwrap(), "done");
        }
        // The connection thread takes the callback back just after the last piece arrives.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while cancel.callback_count() > 0 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(cancel.callback_count(), 0);
    }

    #[test]
    fn a_fake_client_and_prepared_responses_need_no_network() {
        let fake = |request: Request, _: &CancelToken| {
            assert_eq!(request.header_value("X-API-KEY"), Some("k"));
            assert_eq!(request.body_text(), "{}");
            Ok(Response::json_value(
                &ubume_json::json!({ "url": request.url, "n": 1.0 }),
            ))
        };
        let client: &dyn HttpClient = &fake;
        let request = Request::post("http://fake/models")
            .header("x-api-key", "k")
            .body("{}");
        let response = client.send(request, &CancelToken::new());
        assert_eq!(
            response.unwrap().text().unwrap(),
            "{\"url\":\"http://fake/models\",\"n\":1}"
        );

        let mut broken = Response::new(503)
            .with_body("one")
            .with_body("two")
            .with_body_error(HttpError::timeout());
        assert!(!broken.ok());
        assert_eq!(broken.chunk().unwrap().as_deref(), Some(&b"one"[..]));
        assert_eq!(broken.chunk().unwrap().as_deref(), Some(&b"two"[..]));
        assert!(broken.chunk().unwrap_err().is_timeout());
        assert_eq!(broken.chunk().unwrap(), None);
    }
}
