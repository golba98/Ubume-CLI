//! The harness's newline-delimited JSON-RPC transport: requests and their answers, incoming
//! requests and notifications, malformed and split frames, cancellation, deadlines, and what
//! closing or losing the input does to pending requests.

use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::provider_runtime::local_harness::runtime::transport::{
    ABORTED_MESSAGE, HarnessTransport, LineTransport, RequestOptions, RpcError, RpcReply,
    request_blocking,
};
use ubume_json::{Value, json};

/// The peer's side of a transport: what it reads from us.
struct Peer {
    written: Receiver<Vec<u8>>,
    pending_output: Vec<u8>,
}

struct ChannelWriter(Sender<Vec<u8>>);

impl Write for ChannelWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Input that hands over the chunks the test sends, and ends when the sender is dropped.
struct ChannelReader {
    chunks: Receiver<Vec<u8>>,
    buffer: Vec<u8>,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.buffer.is_empty() {
            match self.chunks.recv() {
                Ok(chunk) => self.buffer = chunk,
                Err(_) => return Ok(0),
            }
        }
        let count = out.len().min(self.buffer.len());
        out[..count].copy_from_slice(&self.buffer[..count]);
        self.buffer.drain(..count);
        Ok(count)
    }
}

/// A transport that is not reading yet, and the peer it writes to.
fn connected() -> (Arc<LineTransport>, Peer) {
    let (written_sender, written) = mpsc::channel();
    let transport = LineTransport::new(ChannelWriter(written_sender));
    let peer = Peer {
        written,
        pending_output: Vec::new(),
    };
    (transport, peer)
}

/// Starts reading; the returned sender is the peer's way in.
fn start(transport: &Arc<LineTransport>) -> Sender<Vec<u8>> {
    let (input, chunks) = mpsc::channel();
    transport.start(ChannelReader {
        chunks,
        buffer: Vec::new(),
    });
    input
}

impl Peer {
    /// The next frame we wrote, parsed.
    fn next_frame(&mut self) -> Value {
        loop {
            if let Some(end) = self.pending_output.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending_output.drain(..=end).collect();
                return ubume_json::parse(std::str::from_utf8(&line[..line.len() - 1]).unwrap())
                    .unwrap();
            }
            let chunk = self
                .written
                .recv_timeout(Duration::from_secs(5))
                .expect("a frame is written");
            self.pending_output.extend(chunk);
        }
    }

    /// Whether we write nothing more for a short while.
    fn stays_quiet(&mut self) -> bool {
        self.pending_output.is_empty()
            && self
                .written
                .recv_timeout(Duration::from_millis(100))
                .is_err()
    }
}

/// Sends a request and returns where its reply arrives.
fn request(
    transport: &Arc<LineTransport>,
    method: &str,
    options: RequestOptions,
) -> Receiver<RpcReply> {
    let (sender, receiver) = mpsc::channel();
    transport.request(
        method,
        json!({ "n": 1 }),
        options,
        Box::new(move |reply| {
            let _ = sender.send(reply);
        }),
    );
    receiver
}

fn reply(receiver: &Receiver<RpcReply>) -> RpcReply {
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the request settles")
}

#[test]
fn a_request_carries_a_fresh_id_and_settles_with_its_answer() {
    let (transport, mut peer) = connected();
    let input = start(&transport);
    let first = request(&transport, "session/open", RequestOptions::default());
    let frame = peer.next_frame();
    let id = frame["id"].as_str().unwrap().to_string();
    assert!(
        regex::Regex::new("^req_[0-9a-f]{32}$")
            .unwrap()
            .is_match(&id),
        "{id}"
    );
    assert_eq!(frame["jsonrpc"], "2.0");
    assert_eq!(frame["method"], "session/open");
    assert_eq!(frame["params"], json!({ "n": 1 }));
    // Unknown and numeric ids are ignored; the answer may arrive split anywhere.
    input
        .send(b"{\"jsonrpc\":\"2.0\",\"id\":\"req_other\",\"result\":1}\n".to_vec())
        .unwrap();
    input
        .send(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":1}\n".to_vec())
        .unwrap();
    let answer =
        format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{id}\",\"result\":{{\"text\":\"h\u{e9}\"}}}}\r\n");
    let bytes = answer.as_bytes();
    let split = answer.find('\u{e9}').unwrap() + 1;
    input.send(bytes[..split].to_vec()).unwrap();
    input.send(bytes[split..].to_vec()).unwrap();
    assert_eq!(reply(&first), Ok(json!({ "text": "hé" })));

    let second = request(&transport, "session/flush", RequestOptions::default());
    let id = peer.next_frame()["id"].as_str().unwrap().to_string();
    input
        .send(format!("{{\"id\":\"{id}\"}}\n").into_bytes())
        .unwrap();
    assert_eq!(reply(&second), Ok(Value::Null));
}

#[test]
fn error_answers_keep_the_peer_code_and_message() {
    let (transport, mut peer) = connected();
    let input = start(&transport);
    for (error, message, code) in [
        (
            json!({ "code": -32000, "message": "boom" }),
            "boom",
            Some(-32000),
        ),
        (json!({ "code": "x" }), "JSON-RPC error", None),
        (json!([1, 2]), "JSON-RPC error", None),
    ] {
        let pending = request(&transport, "m", RequestOptions::default());
        let id = peer.next_frame()["id"].clone();
        let frame = json!({ "jsonrpc": "2.0", "id": id, "error": error, "result": 5 });
        input.send(format!("{frame}\n").into_bytes()).unwrap();
        let failure = reply(&pending).unwrap_err();
        assert_eq!(failure.message, message);
        assert_eq!(failure.code, code);
        assert!(!failure.aborted);
    }
    // An error that is not an object or array leaves the result in charge.
    let pending = request(&transport, "m", RequestOptions::default());
    let id = peer.next_frame()["id"].clone();
    let frame = json!({ "id": id, "error": "text", "result": 5 });
    input.send(format!("{frame}\n").into_bytes()).unwrap();
    assert_eq!(reply(&pending), Ok(json!(5)));
}

#[test]
fn what_follows_an_answer_is_sent_after_it() {
    let (transport, mut peer) = connected();
    let (sender, sent) = (Arc::clone(&transport), Arc::clone(&transport));
    transport.on_request_then(Arc::new(move |method, _, _| {
        if method == "fail" {
            return Err("handler failed".to_string());
        }
        sender.notify("before", json!({}));
        let sent = Arc::clone(&sent);
        let after = move || sent.notify("after", json!({}));
        Ok((json!({}), Some(Box::new(after))))
    }));
    let input = start(&transport);
    input
        .send(b"{\"id\":1,\"method\":\"m\"}\n{\"id\":2,\"method\":\"fail\"}\n".to_vec())
        .unwrap();
    // The two requests are handled side by side, so only the order within one is fixed.
    let frames: Vec<_> = (0..4).map(|_| peer.next_frame()).collect();
    let place = |wanted: &dyn Fn(&serde_json::Value) -> bool| frames.iter().position(wanted);
    let before = place(&|frame| frame["method"] == "before").expect("the notice before");
    let answer = place(&|frame| frame["id"] == 1).expect("the answer");
    let after = place(&|frame| frame["method"] == "after").expect("the notice after");
    assert!(before < answer && answer < after, "{frames:?}");
    assert!(place(&|frame| frame["id"] == 2 && frame["error"].is_object()).is_some());
}

#[test]
fn a_request_that_waits_for_its_place_follows_every_earlier_one() {
    for _ in 0..50 {
        let (transport, mut peer) = connected();
        let done = Arc::new(Mutex::new(Vec::new()));
        let order = Arc::clone(&done);
        transport.on_request_then(Arc::new(move |method, _, place| {
            // The middle one neither waits nor holds up the last.
            if method != "hasty" {
                place.wait();
                std::thread::sleep(Duration::from_micros(200));
                order.lock().unwrap().push(method);
                place.release();
            }
            Ok((json!({}), None))
        }));
        let input = start(&transport);
        let request = |id, method| format!("{{\"id\":{id},\"method\":\"{method}\"}}\n");
        let requests = ["first", "hasty", "second", "third"];
        let lines = requests.iter().enumerate();
        let lines: String = lines.map(|(id, method)| request(id, method)).collect();
        input.send(lines.into_bytes()).unwrap();
        for _ in requests {
            peer.next_frame();
        }
        assert_eq!(*done.lock().unwrap(), ["first", "second", "third"]);
    }
}

#[test]
fn incoming_requests_are_answered_or_refused() {
    let (transport, mut peer) = connected();
    transport.on_request(Arc::new(|method, params| {
        if method == "fail" {
            Err("handler failed".to_string())
        } else {
            Ok(json!({ "method": method, "params": params }))
        }
    }));
    let input = start(&transport);
    input
        .send(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tool/policy\",\"params\":[1]}\n".to_vec(),
        )
        .unwrap();
    assert_eq!(
        peer.next_frame(),
        json!({ "jsonrpc": "2.0", "id": 3, "result": { "method": "tool/policy", "params": {} } })
    );
    input
        .send(b"{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"method\":\"fail\"}\n".to_vec())
        .unwrap();
    assert_eq!(
        peer.next_frame(),
        json!({ "jsonrpc": "2.0", "id": "a", "error": { "code": -32603, "message": "handler failed" } })
    );

    let (bare, mut bare_peer) = connected();
    let bare_input = start(&bare);
    bare_input
        .send(b"{\"id\":1,\"method\":\"tool/policy\"}\n".to_vec())
        .unwrap();
    assert_eq!(
        bare_peer.next_frame(),
        json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32601, "message": "method not found: tool/policy" } })
    );
}

#[test]
fn notifications_arrive_in_order_and_malformed_lines_are_ignored() {
    let (transport, mut peer) = connected();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let (done, finished) = mpsc::channel();
    transport.on_notification(Arc::new(move |method, params| {
        record
            .lock()
            .unwrap()
            .push((method.clone(), Value::Object(params)));
        if method == "last" {
            let _ = done.send(());
        }
    }));
    let input = start(&transport);
    input
        .send(
            concat!(
                "not json\n",
                "\n",
                "   \n",
                "[1,2]\n",
                "5\n",
                "null\n",
                "{\"method\":5}\n",
                "{\"id\":null,\"method\":\"first\",\"params\":{\"a\":1}}\n",
                "  {\"method\":\"second\",\"params\":\"text\"}  \n",
                "{\"method\":\"third\",\"params\":null}\n",
                "{\"method\":\"last\"}\n",
            )
            .as_bytes()
            .to_vec(),
        )
        .unwrap();
    finished.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("first".to_string(), json!({ "a": 1 })),
            ("second".to_string(), json!({})),
            ("third".to_string(), json!({})),
            ("last".to_string(), json!({})),
        ]
    );
    assert!(peer.stays_quiet());
}

#[test]
fn losing_the_input_fails_pending_requests_and_drops_an_unfinished_line() {
    let (transport, mut peer) = connected();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    transport.on_notification(Arc::new(move |method, _| {
        record.lock().unwrap().push(method)
    }));
    let input = start(&transport);
    let pending = request(&transport, "initialize", RequestOptions::default());
    peer.next_frame();
    input.send(b"{\"method\":\"unfinished\"}".to_vec()).unwrap();
    drop(input);
    assert_eq!(reply(&pending), Err(RpcError::new("JSON-RPC input closed")));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn closing_fails_pending_requests_and_ignores_later_frames() {
    let (transport, mut peer) = connected();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    transport.on_notification(Arc::new(move |method, _| {
        record.lock().unwrap().push(method)
    }));
    let input = start(&transport);
    let pending = request(&transport, "session/prompt", RequestOptions::default());
    let id = peer.next_frame()["id"].clone();
    transport.close();
    assert_eq!(
        reply(&pending),
        Err(RpcError::new("JSON-RPC transport closed"))
    );
    input
        .send(
            format!(
                "{}\n{{\"method\":\"late\"}}\n",
                json!({ "id": id, "result": 1 })
            )
            .into_bytes(),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn cancellation_and_deadlines_abandon_a_request() {
    let (transport, mut peer) = connected();
    let input = start(&transport);

    let cancelled = CancelToken::new();
    cancelled.cancel();
    let refused = request(
        &transport,
        "initialize",
        RequestOptions {
            cancel: Some(cancelled),
            timeout: None,
        },
    );
    let failure = reply(&refused).unwrap_err();
    assert_eq!(failure.message, ABORTED_MESSAGE);
    assert!(failure.aborted);
    assert!(
        peer.stays_quiet(),
        "a request cancelled beforehand is never sent"
    );

    let token = CancelToken::new();
    let pending = request(
        &transport,
        "session/open",
        RequestOptions {
            cancel: Some(token.clone()),
            timeout: None,
        },
    );
    let id = peer.next_frame()["id"].clone();
    token.cancel();
    let failure = reply(&pending).unwrap_err();
    assert!(failure.aborted);
    // A late answer for the abandoned request is ignored.
    input
        .send(format!("{}\n", json!({ "id": id, "result": 1 })).into_bytes())
        .unwrap();

    let deadline = request(
        &transport,
        "session/flush",
        RequestOptions {
            cancel: None,
            timeout: Some((
                Duration::from_millis(50),
                "Local Harness session/flush timed out after 10 seconds.".to_string(),
            )),
        },
    );
    peer.next_frame();
    let failure = reply(&deadline).unwrap_err();
    assert_eq!(
        failure.message,
        "Local Harness session/flush timed out after 10 seconds."
    );
    assert!(!failure.aborted);

    // An answer before the deadline wins.
    let answered = std::thread::spawn({
        let transport = Arc::clone(&transport);
        move || {
            request_blocking(
                &transport,
                "shutdown",
                json!({}),
                RequestOptions {
                    cancel: None,
                    timeout: Some((Duration::from_secs(5), String::new())),
                },
            )
        }
    });
    let id = peer.next_frame()["id"].clone();
    input
        .send(format!("{}\n", json!({ "id": id, "result": { "ok": true } })).into_bytes())
        .unwrap();
    assert_eq!(answered.join().unwrap(), Ok(json!({ "ok": true })));
}

#[test]
fn notifications_we_send_carry_their_params() {
    let (transport, mut peer) = connected();
    let _input = start(&transport);
    transport.notify("browser.cancel", json!({ "callId": "c" }));
    assert_eq!(
        peer.next_frame(),
        json!({ "jsonrpc": "2.0", "method": "browser.cancel", "params": { "callId": "c" } })
    );
}

/// The reference resolves a promise for an answer, so whoever awaits it carries on only after
/// the rest of the chunk has been handled. A notification written straight after an answer
/// therefore reaches its handler first.
#[test]
fn an_answer_is_delivered_after_the_rest_of_its_chunk() {
    let (transport, mut peer) = connected();
    let order: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&order);
    transport.on_notification(Arc::new(move |method, _| {
        seen.lock().unwrap().push(format!("notification {method}"));
    }));
    let input = start(&transport);

    let (sender, receiver) = mpsc::channel();
    let answered = Arc::clone(&order);
    transport.request(
        "session/prompt",
        json!({}),
        RequestOptions::default(),
        Box::new(move |reply| {
            answered.lock().unwrap().push("answer".to_string());
            let _ = sender.send(reply);
        }),
    );
    let id = peer.next_frame()["id"].as_str().unwrap().to_string();
    let chunk = format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"before\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":\"{id}\",\"result\":7}}\n{{\"jsonrpc\":\"2.0\",\"method\":\"after\"}}\n{{\"jsonrpc\":\"2.0\",\"method\":\"last\"}}\n{{\"jsonrpc\":\"2.0\",\"method\":\"unfinished\""
    );
    input.send(chunk.into_bytes()).unwrap();
    assert_eq!(reply(&receiver), Ok(json!(7)));
    assert_eq!(
        *order.lock().unwrap(),
        [
            "notification before",
            "notification after",
            "notification last",
            "answer"
        ]
    );
}
