//! A loopback-only HTTP server for provider tests: fake model lists, chat endpoints and
//! streamed answers, with no network involved.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

/// A request the server received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackRequest {
    pub method: String,
    /// The path with its query string, as sent.
    pub path: String,
    /// Header names in lower case, in the order received.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl LoopbackRequest {
    /// The first header with this name, compared without regard to case.
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON; `Null` when it is not JSON.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ending {
    /// The response ends properly.
    Complete,
    /// The connection stays open and silent until the server shuts down.
    Stall,
    /// The connection closes before the response is complete.
    Drop,
}

/// What the server answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackResponse {
    status: u16,
    headers: Vec<(String, String)>,
    /// Pieces of the body, each sent after its delay. One piece with no delay is sent with a
    /// content length; otherwise the body is streamed.
    pieces: Vec<(Duration, Vec<u8>)>,
    streamed: bool,
    ending: Ending,
}

impl LoopbackResponse {
    /// An empty response with this status.
    pub fn status(status: u16) -> LoopbackResponse {
        LoopbackResponse {
            status,
            headers: Vec::new(),
            pieces: Vec::new(),
            streamed: false,
            ending: Ending::Complete,
        }
    }

    /// A JSON body.
    pub fn json(status: u16, body: &Value) -> LoopbackResponse {
        LoopbackResponse::status(status)
            .header("content-type", "application/json")
            .body(body.to_string())
    }

    /// A plain text body.
    pub fn text(status: u16, body: &str) -> LoopbackResponse {
        LoopbackResponse::status(status)
            .header("content-type", "text/plain")
            .body(body)
    }

    /// A streamed 200 response, such as server-sent events: each piece is flushed on its
    /// own, `gap` apart.
    pub fn stream<P: AsRef<[u8]>>(
        content_type: &str,
        pieces: impl IntoIterator<Item = P>,
        gap: Duration,
    ) -> LoopbackResponse {
        let mut response = LoopbackResponse::status(200).header("content-type", content_type);
        response.pieces = pieces
            .into_iter()
            .map(|piece| (gap, piece.as_ref().to_vec()))
            .collect();
        response.streamed = true;
        response
    }

    pub fn header(mut self, name: &str, value: &str) -> LoopbackResponse {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    /// Sets the whole body.
    pub fn body(mut self, body: impl AsRef<[u8]>) -> LoopbackResponse {
        self.pieces = vec![(Duration::ZERO, body.as_ref().to_vec())];
        self
    }

    /// Sends the head and the pieces, then goes silent with the connection open.
    pub fn then_stall(mut self) -> LoopbackResponse {
        self.streamed = true;
        self.ending = Ending::Stall;
        self
    }

    /// Sends the head and the pieces, then closes the connection without finishing the body.
    pub fn then_drop(mut self) -> LoopbackResponse {
        self.streamed = true;
        self.ending = Ending::Drop;
        self
    }
}

type Handler = dyn Fn(&LoopbackRequest) -> LoopbackResponse + Send + Sync;

struct Shared {
    closed: AtomicBool,
    requests: Mutex<Vec<LoopbackRequest>>,
}

/// A running server on `127.0.0.1`. Dropping it stops it and releases stalled connections.
pub struct LoopbackServer {
    url: String,
    address: std::net::SocketAddr,
    shared: Arc<Shared>,
}

fn read_request(stream: &mut TcpStream) -> Option<LoopbackRequest> {
    let mut seen = Vec::new();
    let mut buffer = [0u8; 8192];
    let head_end = loop {
        if let Some(position) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return None,
            Ok(count) => seen.extend_from_slice(&buffer[..count]),
        }
    };
    let head = String::from_utf8_lossy(&seen[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = seen[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => body.extend_from_slice(&buffer[..count]),
        }
    }
    Some(LoopbackRequest {
        method,
        path,
        headers,
        body,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

/// Sleeps for `total` in short steps; false when the server closed meanwhile. A step may take
/// much longer than asked for, so the clock says when it is over, not the number of steps.
fn pause(shared: &Shared, total: Duration) -> bool {
    let started = Instant::now();
    while let Some(left) = total.checked_sub(started.elapsed()) {
        if left.is_zero() {
            break;
        }
        if shared.closed.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
    !shared.closed.load(Ordering::SeqCst)
}

fn respond(
    stream: &mut TcpStream,
    response: &LoopbackResponse,
    shared: &Shared,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        response.status,
        reason(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !response.streamed {
        let body: Vec<u8> = response
            .pieces
            .iter()
            .flat_map(|(_, piece)| piece.iter().copied())
            .collect();
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        stream.write_all(head.as_bytes())?;
        stream.write_all(&body)?;
        return stream.flush();
    }
    head.push_str("Transfer-Encoding: chunked\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()?;
    for (delay, piece) in &response.pieces {
        if !pause(shared, *delay) {
            return Ok(());
        }
        if !piece.is_empty() {
            stream.write_all(format!("{:x}\r\n", piece.len()).as_bytes())?;
            stream.write_all(piece)?;
            stream.write_all(b"\r\n")?;
            stream.flush()?;
        }
    }
    match response.ending {
        Ending::Complete => {
            stream.write_all(b"0\r\n\r\n")?;
            stream.flush()
        }
        Ending::Stall => {
            while pause(shared, Duration::from_millis(50)) {}
            Ok(())
        }
        Ending::Drop => Ok(()),
    }
}

impl LoopbackServer {
    /// Starts a server that answers every request with what `handler` returns.
    pub fn start(
        handler: impl Fn(&LoopbackRequest) -> LoopbackResponse + Send + Sync + 'static,
    ) -> LoopbackServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let address = listener.local_addr().expect("the bound address");
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
        });
        let handler: Arc<Handler> = Arc::new(handler);
        let accepting = Arc::clone(&shared);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if accepting.closed.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                let (shared, handler) = (Arc::clone(&accepting), Arc::clone(&handler));
                thread::spawn(move || {
                    let Some(request) = read_request(&mut stream) else {
                        return;
                    };
                    shared
                        .requests
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(request.clone());
                    let response = handler(&request);
                    let _ = respond(&mut stream, &response, &shared);
                    let _ = stream.shutdown(Shutdown::Both);
                });
            }
        });
        LoopbackServer {
            url: format!("http://{address}"),
            address,
            shared,
        }
    }

    /// The base URL, such as `http://127.0.0.1:43123`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Every request received so far, in order of arrival.
    pub fn requests(&self) -> Vec<LoopbackRequest> {
        self.shared
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(self.address);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn exchange(url: &str, request: &str) -> String {
        let mut stream = TcpStream::connect(url.trim_start_matches("http://")).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn requests_are_recorded_and_answered() {
        let server = LoopbackServer::start(|request| {
            if request.path == "/v1/models" {
                LoopbackResponse::json(
                    200,
                    &json!({ "data": [{ "id": request.header("X-Api-Key") }] }),
                )
            } else {
                LoopbackResponse::text(404, "nope").header("x-why", "missing")
            }
        });
        let answer = exchange(
            server.url(),
            "GET /v1/models HTTP/1.1\r\nHost: x\r\nx-api-key: k1\r\n\r\n",
        );
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(
            answer.ends_with("\r\n\r\n{\"data\":[{\"id\":\"k1\"}]}"),
            "{answer}"
        );
        let answer = exchange(
            server.url(),
            "POST /other?x=1 HTTP/1.1\r\nContent-Length: 7\r\n\r\n{\"a\":1}",
        );
        assert!(
            answer.starts_with("HTTP/1.1 404 Not Found\r\n")
                && answer.contains("x-why: missing\r\n"),
            "{answer}"
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            (requests[1].method.as_str(), requests[1].path.as_str()),
            ("POST", "/other?x=1")
        );
        assert_eq!(requests[1].json(), json!({ "a": 1 }));
        assert_eq!(requests[1].body_text(), "{\"a\":1}");
    }

    #[test]
    fn a_stream_arrives_in_pieces_and_can_stall_or_drop() {
        let server = LoopbackServer::start(|request| match request.path.as_str() {
            "/sse" => LoopbackResponse::stream(
                "text/event-stream",
                ["data: 1\n\n", "data: 2\n\n"],
                Duration::from_millis(5),
            ),
            "/drop" => LoopbackResponse::status(200).body("half").then_drop(),
            _ => LoopbackResponse::status(200).body("begin").then_stall(),
        });
        let answer = exchange(server.url(), "GET /sse HTTP/1.1\r\n\r\n");
        assert!(
            answer.contains("Transfer-Encoding: chunked\r\n"),
            "{answer}"
        );
        assert!(
            answer.ends_with("9\r\ndata: 1\n\n\r\n9\r\ndata: 2\n\n\r\n0\r\n\r\n"),
            "{answer}"
        );
        let answer = exchange(server.url(), "GET /drop HTTP/1.1\r\n\r\n");
        assert!(
            answer.ends_with("4\r\nhalf\r\n"),
            "the body never finishes: {answer}"
        );

        let url = server.url().to_string();
        let stalled = thread::spawn(move || exchange(&url, "GET /stall HTTP/1.1\r\n\r\n"));
        thread::sleep(Duration::from_millis(100));
        assert!(!stalled.is_finished(), "a stalled response stays open");
        drop(server);
        assert!(
            stalled.join().unwrap().ends_with("5\r\nbegin\r\n"),
            "closing the server releases it"
        );
    }
}
