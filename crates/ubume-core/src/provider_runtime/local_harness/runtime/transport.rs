//! Newline-delimited JSON-RPC 2.0 over a child's pipes, as the harness and browser scripts
//! speak it (`@deepseek-ai/dsh-sdk-protocol`'s `JsonRpcLineTransport`). A frame with `id`
//! and `method` is a request, `id` alone a response and `method` alone a notification.
//! Malformed lines are ignored; a failed request handler becomes an error frame.
//!
//! Replies are delivered to callbacks, never on the thread that sent the request: on the
//! reader thread when the answer arrives, or on a thread of their own when the request is
//! aborted, times out or the transport closes. A caller may therefore send while holding its
//! own locks, as long as its callbacks take them only after the send returns.
//!
//! An answer is delivered only once every line that arrived with it has been handled. The
//! reference resolves a promise for the answer, and whoever awaits it continues after the
//! rest of the chunk: a notification written straight after an answer still reaches its
//! handler before the request's caller carries on.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use ubume_json::{Object, Value};

use crate::cancel::CancelToken;
use crate::latch::Latch;

/// Why a request produced no result.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// The text the reference's rejection carries.
    pub message: String,
    /// The peer's error code, for an error response.
    pub code: Option<i64>,
    /// Set when the request was abandoned because its cancel token fired.
    pub aborted: bool,
}

impl RpcError {
    /// A failure with `message` alone.
    pub fn new(message: impl Into<String>) -> RpcError {
        RpcError {
            message: message.into(),
            code: None,
            aborted: false,
        }
    }
}

/// The outcome of one request.
pub type RpcReply = Result<Value, RpcError>;

/// Receives a request's outcome.
pub type ReplyCallback = Box<dyn FnOnce(RpcReply) + Send>;

/// An answer that has arrived and waits for the rest of its chunk to be handled.
type Answer = Box<dyn FnOnce() + Send>;

/// How much one read takes at most: the size of the chunks the reference's runtime reads a
/// child's output in.
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Limits on one request: a token that abandons it, and a deadline after which it fails with
/// the given message.
#[derive(Clone, Default)]
pub struct RequestOptions {
    pub cancel: Option<CancelToken>,
    pub timeout: Option<(Duration, String)>,
}

/// The message a request abandoned through its cancel token fails with: what an aborted
/// `AbortController` gives as its reason.
pub const ABORTED_MESSAGE: &str = "This operation was aborted";

/// One end of a JSON-RPC conversation. The harness runtime talks to its child through this,
/// so tests can stand in for the child.
pub trait HarnessTransport: Send + Sync {
    /// Sends a request; `on_reply` receives the result later, from another thread.
    fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
        on_reply: ReplyCallback,
    );

    /// Sends a notification.
    fn notify(&self, method: &str, params: Value);

    /// Stops delivering incoming frames and fails every pending request with
    /// `JSON-RPC transport closed`. The pipes stay open.
    fn close(&self);
}

/// Sends a request and blocks until its outcome. Must not be called from the thread that
/// reads the transport's replies.
pub fn request_blocking(
    transport: &dyn HarnessTransport,
    method: &str,
    params: Value,
    options: RequestOptions,
) -> RpcReply {
    let (sender, receiver) = mpsc::channel();
    transport.request(
        method,
        params,
        options,
        Box::new(move |reply| {
            let _ = sender.send(reply);
        }),
    );
    receiver
        .recv()
        .unwrap_or_else(|_| Err(RpcError::new("JSON-RPC transport closed")))
}

/// Runs `callback` with `reply` on a thread of its own.
pub(crate) fn deliver_later(callback: ReplyCallback, reply: RpcReply) {
    thread::spawn(move || callback(reply));
}

/// Answers an incoming request: the result, or an error message sent with code -32603.
pub type RequestHandler = Arc<dyn Fn(String, Object) -> Result<Value, String> + Send + Sync>;

/// Runs once the answer to a request is on its way.
pub type AfterAnswer = Box<dyn FnOnce() + Send>;

/// The place of a request in the order of arrival. Every request is handled on a thread of its
/// own; one that must not overtake those before it, or be overtaken, waits for its turn and
/// lets the next one go on when it has done what the order matters for. Dropping it does that
/// too.
pub struct Place {
    before: Latch,
    done: Latch,
}

impl Place {
    /// Returns when every earlier request has let the next one go on.
    pub fn wait(&self) {
        self.before.wait();
    }

    /// Lets the next request go on, as soon as it is this one's turn.
    pub fn release(&self) {
        let done = self.done.clone();
        self.before.on_set(move || done.set());
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.release();
    }
}

/// Hands out [`Place`]s: each comes after all those handed out before it.
#[derive(Default)]
pub struct Places {
    /// Set when the last place handed out lets the next one go on.
    last: Option<Latch>,
}

impl Places {
    pub fn new() -> Places {
        Places::default()
    }

    /// The place after the last one handed out.
    #[allow(clippy::should_implement_trait)] // It never ends, and is no iterator.
    pub fn next(&mut self) -> Place {
        let done = Latch::new();
        let before = self.last.replace(done.clone());
        let before = before.unwrap_or_else(Latch::already_set);
        Place { before, done }
    }
}

/// Like [`RequestHandler`], with a place in the order and something left to do after an answer.
pub type FollowedHandler = Arc<
    dyn Fn(String, Object, Place) -> Result<(Value, Option<AfterAnswer>), String> + Send + Sync,
>;

/// Receives an incoming notification on the reader thread, in arrival order.
pub type NotificationHandler = Arc<dyn Fn(String, Object) + Send + Sync>;

/// A request waiting for its answer. Dropping it stops its deadline timer.
struct Pending {
    callback: ReplyCallback,
    _timer: Option<Sender<()>>,
}

#[derive(Default)]
struct Shared {
    pending: HashMap<String, Pending>,
    detached: bool,
    request_handler: Option<FollowedHandler>,
    notification_handler: Option<NotificationHandler>,
    /// The order of the requests that arrive.
    places: Places,
}

/// The transport over a child's standard input and output.
pub struct LineTransport {
    shared: Mutex<Shared>,
    writer: Mutex<Option<Sender<Vec<u8>>>>,
    /// Bytes handed to the writer that the other side has not taken yet.
    unwritten: Arc<AtomicUsize>,
    started: AtomicBool,
    input_ended: Latch,
}

impl LineTransport {
    /// A transport writing to `output`. Writes are queued and made on a thread of their own,
    /// in order, so a child that is slow to read never blocks the sender.
    pub fn new(output: impl Write + Send + 'static) -> Arc<LineTransport> {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let unwritten = Arc::new(AtomicUsize::new(0));
        let waiting = Arc::clone(&unwritten);
        thread::spawn(move || {
            let mut output = output;
            for bytes in receiver {
                if output
                    .write_all(&bytes)
                    .and_then(|()| output.flush())
                    .is_err()
                {
                    // The child stopped reading; its exit closes the transport.
                    break;
                }
                waiting.fetch_sub(bytes.len(), Ordering::SeqCst);
            }
        });
        Arc::new(LineTransport {
            shared: Mutex::new(Shared::default()),
            writer: Mutex::new(Some(sender)),
            unwritten,
            started: AtomicBool::new(false),
            input_ended: Latch::new(),
        })
    }

    /// How many bytes wait for the other side to read them.
    pub fn unwritten_bytes(&self) -> usize {
        self.unwritten.load(Ordering::SeqCst)
    }

    /// Set once the other side has closed its end, or reading from it failed.
    pub fn input_ended(&self) -> Latch {
        self.input_ended.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs the incoming request handler, replacing any earlier one.
    pub fn on_request(&self, handler: RequestHandler) {
        self.on_request_then(Arc::new(move |method, params, _place| {
            handler(method, params).map(|answer| (answer, None))
        }));
    }

    /// Installs an incoming request handler that goes on after its answers, replacing any
    /// earlier one. Whatever it sends then arrives after the answer.
    pub fn on_request_then(&self, handler: FollowedHandler) {
        self.lock().request_handler = Some(handler);
    }

    /// Installs the notification handler, replacing any earlier one.
    pub fn on_notification(&self, handler: NotificationHandler) {
        self.lock().notification_handler = Some(handler);
    }

    /// Starts reading frames from `input` on a thread of its own. Only the first call reads.
    pub fn start(self: &Arc<Self>, input: impl Read + Send + 'static) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let transport = Arc::clone(self);
        thread::spawn(move || {
            transport.read_frames(input);
            transport.input_ended.set();
        });
    }

    fn read_frames(self: &Arc<Self>, input: impl Read) {
        let transport = self;
        // One read holds what one chunk holds in the reference's runtime.
        let mut reader = BufReader::with_capacity(READ_CHUNK_BYTES, input);
        let mut line = Vec::new();
        // Answers of the chunk in hand, delivered when its last whole line is handled.
        let mut answers: Vec<Answer> = Vec::new();
        let deliver = |answers: &mut Vec<Answer>| {
            for answer in answers.drain(..) {
                answer();
            }
        };
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => {
                    deliver(&mut answers);
                    transport.fail_pending("JSON-RPC input closed");
                    return;
                }
                Ok(_) => {
                    // A last line without its newline is never handled.
                    let Some(bytes) = line.strip_suffix(b"\n") else {
                        deliver(&mut answers);
                        transport.fail_pending("JSON-RPC input closed");
                        return;
                    };
                    let text = String::from_utf8_lossy(bytes);
                    let trimmed = ubume_text::js::trim(&text);
                    if !trimmed.is_empty() {
                        transport.handle_line(trimmed, &mut answers);
                    }
                    if !reader.buffer().contains(&b'\n') {
                        deliver(&mut answers);
                    }
                }
                Err(error) => {
                    deliver(&mut answers);
                    transport.fail_pending(&error.to_string());
                    return;
                }
            }
        }
    }

    fn write(&self, message: &Value) {
        let mut bytes = ubume_json::stringify(message).into_bytes();
        bytes.push(b'\n');
        if let Some(sender) = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            self.unwritten.fetch_add(bytes.len(), Ordering::SeqCst);
            let _ = sender.send(bytes);
        }
    }

    fn handle_line(self: &Arc<Self>, line: &str, answers: &mut Vec<Answer>) {
        let Ok(Value::Object(frame)) = ubume_json::parse(line) else {
            return;
        };
        let id = frame
            .get("id")
            .filter(|id| id.is_string() || id.is_number())
            .cloned();
        let method = frame
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (id, method) {
            (Some(id), Some(method)) => self.handle_request(id, method, object_params(&frame)),
            (Some(id), None) => self.handle_response(&id, &frame, answers),
            (None, Some(method)) => {
                let handler = {
                    let shared = self.lock();
                    if shared.detached {
                        return;
                    }
                    shared.notification_handler.clone()
                };
                if let Some(handler) = handler {
                    handler(method, object_params(&frame));
                }
            }
            (None, None) => {}
        }
    }

    fn handle_request(self: &Arc<Self>, id: Value, method: String, params: Object) {
        let (handler, place) = {
            let mut shared = self.lock();
            if shared.detached {
                return;
            }
            let place = shared.places.next();
            (shared.request_handler.clone(), place)
        };
        let Some(handler) = handler else {
            self.write_error(&id, -32601, &format!("method not found: {method}"));
            return;
        };
        let transport = Arc::clone(self);
        thread::spawn(move || match handler(method, params, place) {
            Ok((result, after)) => {
                let mut response = Object::new();
                response.insert("jsonrpc".into(), Value::from("2.0"));
                response.insert("id".into(), id);
                response.insert("result".into(), result);
                transport.write(&Value::Object(response));
                if let Some(after) = after {
                    after();
                }
            }
            Err(message) => transport.write_error(&id, -32603, &message),
        });
    }

    fn handle_response(&self, id: &Value, frame: &Object, answers: &mut Vec<Answer>) {
        let Some(key) = id.as_str() else {
            return;
        };
        let callback = {
            let mut shared = self.lock();
            if shared.detached {
                return;
            }
            shared.pending.remove(key)
        };
        let Some(Pending { callback, .. }) = callback else {
            return;
        };
        if let Some(error @ (Value::Object(_) | Value::Array(_))) = frame.get("error") {
            let field = |key: &str| error.as_object().and_then(|error| error.get(key));
            let failure = RpcError {
                message: field("message")
                    .and_then(Value::as_str)
                    .unwrap_or("JSON-RPC error")
                    .to_string(),
                code: field("code")
                    .and_then(Value::as_f64)
                    .map(|code| code as i64),
                aborted: false,
            };
            answers.push(Box::new(move || callback(Err(failure))));
            return;
        }
        let result = frame.get("result").cloned().unwrap_or(Value::Null);
        answers.push(Box::new(move || callback(Ok(result))));
    }

    fn write_error(&self, id: &Value, code: i64, message: &str) {
        let mut error = Object::new();
        error.insert("code".into(), Value::from(code));
        error.insert("message".into(), Value::from(message));
        let mut response = Object::new();
        response.insert("jsonrpc".into(), Value::from("2.0"));
        response.insert("id".into(), id.clone());
        response.insert("error".into(), Value::Object(error));
        self.write(&Value::Object(response));
    }

    fn fail_pending(&self, message: &str) {
        let pending: Vec<Pending> = self
            .lock()
            .pending
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in pending {
            deliver_later(entry.callback, Err(RpcError::new(message)));
        }
    }

    /// Fails the pending request `id` with `error`, if it is still pending.
    fn abandon(&self, id: &str, error: RpcError) {
        let entry = self.lock().pending.remove(id);
        if let Some(entry) = entry {
            deliver_later(entry.callback, Err(error));
        }
    }
}

/// `params` as an object: arrays and other values count as no parameters.
fn object_params(frame: &Object) -> Object {
    frame
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// A fresh request id: `req_` and 32 hexadecimal digits.
fn request_id() -> String {
    format!("req_{}", uuid::Uuid::new_v4().simple())
}

impl HarnessTransport for Arc<LineTransport> {
    fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
        on_reply: ReplyCallback,
    ) {
        if options
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            let mut error = RpcError::new(ABORTED_MESSAGE);
            error.aborted = true;
            deliver_later(on_reply, Err(error));
            return;
        }
        let id = request_id();
        let mut message = Object::new();
        message.insert("jsonrpc".into(), Value::from("2.0"));
        message.insert("id".into(), Value::from(id.as_str()));
        message.insert("method".into(), Value::from(method));
        message.insert("params".into(), params);
        let timer = options.timeout.map(|(limit, timeout_message)| {
            let (stop, stopped) = mpsc::channel::<()>();
            let transport = Arc::downgrade(self);
            let key = id.clone();
            thread::spawn(move || {
                // The sender is dropped when the request settles, which ends the wait early.
                if stopped.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout)
                    && let Some(transport) = transport.upgrade()
                {
                    transport.abandon(&key, RpcError::new(timeout_message));
                }
            });
            stop
        });
        self.lock().pending.insert(
            id.clone(),
            Pending {
                callback: on_reply,
                _timer: timer,
            },
        );
        if let Some(cancel) = options.cancel {
            let transport = Arc::downgrade(self);
            let key = id.clone();
            cancel.on_cancel(move || {
                if let Some(transport) = transport.upgrade() {
                    let mut error = RpcError::new(ABORTED_MESSAGE);
                    error.aborted = true;
                    transport.abandon(&key, error);
                }
            });
        }
        self.write(&Value::Object(message));
    }

    fn notify(&self, method: &str, params: Value) {
        let mut message = Object::new();
        message.insert("jsonrpc".into(), Value::from("2.0"));
        message.insert("method".into(), Value::from(method));
        message.insert("params".into(), params);
        self.write(&Value::Object(message));
    }

    fn close(&self) {
        self.lock().detached = true;
        self.fail_pending("JSON-RPC transport closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_reached_in_the_order_they_were_taken() {
        let mut places = Places::new();
        let taken: Vec<Place> = (0..100).map(|_| places.next()).collect();
        let order = Mutex::new(Vec::new());
        thread::scope(|scope| {
            // The threads start from the last place, so none finds its turn by luck.
            for (number, place) in taken.into_iter().enumerate().rev() {
                let order = &order;
                scope.spawn(move || {
                    place.wait();
                    order.lock().unwrap().push(number);
                    // Every third one leaves it to the drop.
                    if number % 3 != 0 {
                        place.release();
                    }
                });
            }
        });
        assert_eq!(*order.lock().unwrap(), (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn places_released_before_their_turn_still_wait_for_it() {
        let mut places = Places::new();
        let first = places.next();
        let mut taken: Vec<Place> = (0..99).map(|_| places.next()).collect();
        let last = places.next();
        thread::scope(|scope| {
            // Released from the back, and dropped, while the first is still held.
            while let Some(place) = taken.pop() {
                scope.spawn(move || drop(place));
            }
        });
        assert!(!last.before.is_set());
        drop(first);
        assert!(last.before.is_set());
    }
}
