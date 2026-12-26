//! The proxy between Chromium and the network. Reference: `bin/ubume-browser-proxy.js`.
//!
//! Chromium sends every request of a page through here, redirects included, so this is where
//! the network policy holds:
//!
//! - it listens on 127.0.0.1 only and wants a name and password made for this run;
//! - every address is put to the caller's predicate;
//! - a host is resolved once and the connection goes to the first address of that answer, so
//!   a name cannot be pointed elsewhere between the check and the connection;
//! - a host that is not itself a loopback name may not resolve to an address of this machine
//!   or of a private network, and nothing may connect to the proxy's own port.
//!
//! The reference leaves reading HTTP to Node. What Node's parser refuses is refused here too,
//! and so is what two programs could read in two ways; nothing is passed on as it arrived,
//! only what was understood. Nothing is logged.

mod http;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::Engine;
use sha2::{Digest, Sha256};
use ubume_core::Platform;
use ubume_core::computer_use::browser::{browser_url, is_loopback_url};

use self::http::{Body, Framing, Head, RequestLine};

/// How long a server's connection may carry nothing, in either direction, before it is ended,
/// and how long a write may make no progress.
const UPSTREAM_IDLE: Duration = Duration::from_secs(30);
/// Node's limits on a client: a new connection has a minute for its first head, a kept one
/// five seconds to begin the next, and a request five minutes in all.
const HEAD_TIME: Duration = Duration::from_secs(60);
const KEEP_ALIVE: Duration = Duration::from_secs(5);
const REQUEST_TIME: Duration = Duration::from_secs(300);
/// How often a waiting read looks at the clock and at whether its work is over.
const POLL: Duration = Duration::from_millis(100);
/// How many connections are served at once; further ones wait to be accepted.
const MAX_CONNECTIONS: usize = 256;
/// What one connection may send ahead of the request being answered before it is left unread.
const MAX_AHEAD: usize = 64 * 1024;

const DENIED: &str = "Browser network access denied.";
const UNAVAILABLE: &str = "Local browser server unavailable.";
const UNAUTHORIZED: &str = "Proxy authentication required.";
const CHALLENGE: &str = "Proxy-Authenticate: Basic realm=\"ubume-browser\"\r\n";

type Allowed = Arc<dyn Fn(&str) -> bool + Send + Sync>;
type Resolver = Box<dyn Fn(&str) -> io::Result<Vec<IpAddr>> + Send + Sync>;

/// The proxy. Dropping it closes it.
pub struct BrowserProxy {
    url: String,
    username: String,
    password: String,
    shared: Arc<Shared>,
    accepting: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    allowed: Allowed,
    resolve: Resolver,
    /// What follows `Basic ` in a request that may pass.
    token: String,
    port: u16,
    /// [`UPSTREAM_IDLE`], or less in a test.
    idle: Duration,
    state: Mutex<State>,
    /// A connection ended, or the proxy was closed.
    changed: Condvar,
}

#[derive(Default)]
struct State {
    closed: bool,
    next: u64,
    /// Every open socket, to both sides, so that closing can cut them.
    sockets: HashMap<u64, Arc<TcpStream>>,
    connections: usize,
}

impl BrowserProxy {
    /// Listens on a port of 127.0.0.1 the system picks. `allowed` is asked about every
    /// address, as Node writes it: `http://host/path`, or `ws://…` for a socket upgrade.
    pub fn start(allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>) -> Result<BrowserProxy, String> {
        BrowserProxy::launch(
            allowed,
            Box::new(|host| {
                Ok((host, 0)
                    .to_socket_addrs()?
                    .map(|found| found.ip())
                    .collect())
            }),
            UPSTREAM_IDLE,
        )
    }

    fn launch(allowed: Allowed, resolve: Resolver, idle: Duration) -> Result<BrowserProxy, String> {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let username = secret();
        let password = secret();
        let shared = Arc::new(Shared {
            allowed,
            resolve,
            token: base64::engine::general_purpose::STANDARD
                .encode(format!("{username}:{password}")),
            port,
            idle,
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let accepting = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .spawn(move || accept(&listener, &shared))
                .map_err(|error| error.to_string())?
        };
        Ok(BrowserProxy {
            url: format!("http://127.0.0.1:{port}"),
            username,
            password,
            shared,
            accepting: Mutex::new(Some(accepting)),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    /// Cuts every connection, then gives the port back.
    pub fn close(&self) {
        let mut accepting = self
            .accepting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        {
            let mut state = self.shared.lock();
            state.closed = true;
            for socket in state.sockets.values() {
                cut(socket);
            }
        }
        self.shared.changed.notify_all();
        let Some(accepting) = accepting.take() else {
            return;
        };
        // Wakes a waiting `accept`; the thread drops the listener as it ends.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.shared.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        let _ = accepting.join();
        // The connection threads notice their cut sockets at once. One that waits for a
        // name to resolve is not waited for: it finds the proxy closed and connects nowhere.
        let state = self.shared.lock();
        let _ = self
            .shared
            .changed
            .wait_timeout_while(state, Duration::from_secs(1), |state| state.connections > 0);
    }
}

impl Drop for BrowserProxy {
    fn drop(&mut self) {
        self.close();
    }
}

/// Sixteen random bytes in hex. A version 4 id has only 122 random bits, so two are mixed.
fn secret() -> String {
    let mut hash = Sha256::new();
    hash.update(uuid::Uuid::new_v4().as_bytes());
    hash.update(uuid::Uuid::new_v4().as_bytes());
    hash.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Notes a socket so that closing cuts it; `None` once the proxy is closed.
    fn track(&self, socket: &Arc<TcpStream>) -> Option<Tracked<'_>> {
        let mut state = self.lock();
        if state.closed {
            return None;
        }
        state.next += 1;
        let id = state.next;
        state.sockets.insert(id, Arc::clone(socket));
        Some(Tracked { shared: self, id })
    }

    /// The address to connect to for `address`, or `None` when it may not be reached. The
    /// host is resolved here and nowhere else.
    fn permitted(&self, address: &Address) -> Option<SocketAddr> {
        let host = address.host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() {
            return None;
        }
        let local = is_loopback_url(&address.href);
        let own_port = address.port == self.port;
        let literal = host.parse::<IpAddr>().ok();
        if own_port && (local || literal.is_some_and(is_loopback_ip)) {
            return None;
        }
        let found = match literal {
            Some(ip) => vec![ip],
            None => (self.resolve)(host).ok()?,
        };
        let refused = |ip: &IpAddr| {
            (own_port && is_loopback_ip(*ip))
                || (!local && (is_loopback_ip(*ip) || is_private_or_metadata_ip(*ip)))
        };
        if found.iter().any(refused) || self.is_closed() {
            return None;
        }
        Some(SocketAddr::new(*found.first()?, address.port))
    }
}

struct Tracked<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.shared.lock().sockets.remove(&self.id);
    }
}

/// Whether `ip` is on this machine: 127.0.0.0/8, `::1` or such an IPv4 address mapped.
fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => mapped.is_loopback(),
            None => ip.is_loopback(),
        },
    }
}

/// Whether `ip` is private (RFC 1918 and `fc00::/7`), link-local (cloud metadata included),
/// shared (100.64.0.0/10), loopback or unspecified, or, which the reference does not look at,
/// kept for protocols (192.0.0.0/24), multicast, reserved, Azure's metadata address, or an
/// IPv6 address that leads to one of these through a translator or a tunnel.
///
/// 198.18.0.0/15 stays reachable: VPN programs with made-up DNS answers give every public name
/// an address in it.
fn is_private_or_metadata_ip(ip: IpAddr) -> bool {
    let v4 = |ip: Ipv4Addr| {
        let [a, b, c, _] = ip.octets();
        matches!(
            (a, b, c),
            (0 | 10 | 127 | 224..=255, _, _)
                | (100, 64..=127, _)
                | (169, 254, _)
                | (172, 16..=31, _)
                | (192, 0, 0)
                | (192, 168, _)
        ) || ip == Ipv4Addr::new(168, 63, 129, 16)
    };
    let ip = match ip {
        IpAddr::V4(ip) => return v4(ip),
        IpAddr::V6(ip) => ip,
    };
    let parts = ip.segments();
    let inside = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        v4(Ipv4Addr::new(a, b, c, d))
    };
    match parts {
        // Mapped, translated by the well-known NAT64 prefix, or the old compatible form, which
        // `::` and `::1` belong to.
        [0, 0, 0, 0, 0, 0xffff, high, low]
        | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
        | [0, 0, 0, 0, 0, 0, high, low] => inside(high, low),
        // 6to4 carries the address behind its prefix.
        [0x2002, high, low, ..] => inside(high, low),
        // A network's own NAT64 prefix, and Teredo, which hides the address it leads to.
        [0x64, 0xff9b, 1, ..] | [0x2001, 0, ..] => true,
        [first, ..] => {
            // Unique local, link-local, the old site-local, multicast.
            first & 0xfe00 == 0xfc00 || first & 0xff80 == 0xfe80 || first & 0xff00 == 0xff00
        }
    }
}

/// Compares without telling by its time where the two differ.
fn same_secret(given: &[u8], wanted: &[u8]) -> bool {
    given.len() == wanted.len()
        && std::hint::black_box(
            given
                .iter()
                .zip(wanted)
                .fold(0, |differences, (a, b)| differences | (a ^ b)),
        ) == 0
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        {
            let state = shared
                .changed
                .wait_while(shared.lock(), |state| {
                    !state.closed && state.connections >= MAX_CONNECTIONS
                })
                .unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                return;
            }
        }
        let Ok((stream, _)) = listener.accept() else {
            thread::sleep(POLL);
            continue;
        };
        {
            let mut state = shared.lock();
            if state.closed {
                return;
            }
            state.connections += 1;
        }
        let slot = Slot(Arc::clone(shared));
        // Without a thread the connection is dropped, and the slot with it.
        let _ = thread::Builder::new().spawn(move || serve(&slot.0, stream));
    }
}

/// One of the connections served at once.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.lock().connections -= 1;
        self.0.changed.notify_all();
    }
}

/// What the client has sent and not been read yet.
struct Client<'a> {
    stream: &'a TcpStream,
    buffer: Vec<u8>,
}

enum Arrived {
    Bytes,
    Nothing,
    End,
}

impl Client<'_> {
    /// Whether the client has closed, without waiting. What it has sent is kept.
    fn has_left(&mut self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return true;
        }
        let left = loop {
            match self.fill() {
                Arrived::Bytes if self.buffer.len() <= MAX_AHEAD => {}
                Arrived::Bytes | Arrived::Nothing => break false,
                Arrived::End => break true,
            }
        };
        self.stream.set_nonblocking(false).is_err() || left
    }

    /// Waits a moment for more.
    fn fill(&mut self) -> Arrived {
        read_some(self.stream, &mut self.buffer)
    }

    /// Waits for more until `deadline`; `false` when none can come.
    fn more(&mut self, deadline: Instant) -> bool {
        while Instant::now() < deadline {
            match self.fill() {
                Arrived::Bytes => return true,
                Arrived::Nothing => {}
                Arrived::End => return false,
            }
        }
        false
    }

    /// The next request; `None` ends the connection, with nothing said.
    fn request(&mut self, first: bool) -> Option<Head<RequestLine>> {
        let mut begun = first || !self.buffer.is_empty();
        let mut deadline = Instant::now() + if begun { HEAD_TIME } else { KEEP_ALIVE };
        loop {
            match http::request_head(&mut self.buffer) {
                Ok(Some(head)) => return Some(head),
                Ok(None) => {}
                Err(()) => return None,
            }
            if !self.more(deadline) {
                return None;
            }
            if !begun {
                begun = true;
                deadline = Instant::now() + HEAD_TIME;
            }
        }
    }

    /// The next decoded piece of a request's body; `Ok(None)` at its end.
    fn piece(&mut self, body: &mut Body, deadline: Instant) -> Result<Option<Vec<u8>>, ()> {
        loop {
            let piece = body.take(&mut self.buffer)?;
            if !piece.is_empty() {
                return Ok(Some(piece));
            }
            if body.done() {
                return Ok(None);
            }
            if !self.more(deadline) {
                return Err(());
            }
        }
    }
}

fn read_some(mut stream: &TcpStream, buffer: &mut Vec<u8>) -> Arrived {
    let mut chunk = [0; 16 * 1024];
    match stream.read(&mut chunk) {
        Ok(0) => Arrived::End,
        Ok(count) => {
            buffer.extend_from_slice(&chunk[..count]);
            Arrived::Bytes
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Arrived::Nothing
        }
        Err(_) => Arrived::End,
    }
}

/// When a server's connection last carried something.
struct Activity(Mutex<Instant>);

impl Activity {
    fn new() -> Activity {
        Activity(Mutex::new(Instant::now()))
    }

    fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle(&self) -> Duration {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

/// How long one write may block before the time without progress is looked at. On Windows a
/// socket whose write has timed out may not be written again, so there it is the whole limit.
fn write_wait(platform: Platform, limit: Duration) -> Duration {
    if platform == Platform::Win32 {
        limit
    } else {
        limit.min(POLL)
    }
}

/// Writes all of `bytes`; `false` when that fails or nothing is taken for `limit`. Each part
/// taken counts as traffic in `activity`. The socket has a [`write_wait`] timeout.
fn send(
    mut stream: &TcpStream,
    mut bytes: &[u8],
    limit: Duration,
    activity: Option<&Activity>,
) -> bool {
    let mut progressed = Instant::now();
    while !bytes.is_empty() {
        match stream.write(bytes) {
            Ok(0) => return false,
            Ok(count) => {
                bytes = &bytes[count..];
                progressed = Instant::now();
                if let Some(activity) = activity {
                    activity.touch();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && progressed.elapsed() < limit => {}
            Err(_) => return false,
        }
    }
    true
}

fn cut(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
}

/// Ends a connection after an answer. What the client still sends is read and dropped, or the
/// system would reset the connection and the answer could be lost.
fn finish(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut dropped = Vec::new();
    while Instant::now() < deadline && !matches!(read_some(stream, &mut dropped), Arrived::End) {
        dropped.clear();
    }
    cut(stream);
}

fn serve(shared: &Shared, stream: TcpStream) {
    let stream = Arc::new(stream);
    let Some(_tracked) = shared.track(&stream) else {
        return;
    };
    if stream.set_read_timeout(Some(POLL)).is_err()
        || stream
            .set_write_timeout(Some(write_wait(Platform::current(), shared.idle)))
            .is_err()
    {
        return;
    }
    let _ = stream.set_nodelay(true);
    let mut client = Client {
        stream: &stream,
        buffer: Vec::new(),
    };
    let mut first = true;
    while let Some(head) = client.request(first) {
        first = false;
        let Ok(framing) = head.framing() else {
            break;
        };
        let upgrade = head.get("upgrade").is_some()
            && head
                .get("connection")
                .is_some_and(|value| http::has_token(value, b"upgrade"));
        let connect = head.line.method == "CONNECT";
        if connect || upgrade {
            // A tunnel's bytes start after the head: a body announced there could be read
            // either way.
            let announced = match framing {
                Framing::None => false,
                Framing::Length(length) => connect || length > 0,
                Framing::Chunked => true,
            };
            if !announced {
                tunnel(shared, &head, client);
            }
            break;
        }
        match request(shared, &head, framing, &mut client) {
            Then::Next => {}
            Then::Finish => return finish(&stream),
            Then::Cut => break,
        }
    }
    cut(&stream);
}

/// What becomes of the connection after a request.
enum Then {
    Next,
    Finish,
    Cut,
}

fn authorized<L>(shared: &Shared, head: &Head<L>) -> bool {
    head.get("proxy-authorization").is_some_and(|value| {
        value
            .strip_prefix(b"Basic ")
            .is_some_and(|token| same_secret(token.trim_ascii(), shared.token.as_bytes()))
    })
}

/// A target's address, taken apart as `new URL` gives it.
struct Address {
    href: String,
    /// `host:port`, without the port when it is the scheme's own.
    authority: String,
    host: String,
    /// The port written in `href`.
    written_port: Option<u16>,
    /// The port to connect to.
    port: u16,
    path: String,
}

enum Unread {
    /// `new URL` would throw.
    Invalid,
    /// Another protocol, or a user or password in it.
    Denied,
}

impl Address {
    /// Reads an HTTP(S) address and, for an upgrade, a WS(S) one. WS and WSS read exactly as
    /// HTTP and HTTPS do, so they are read as those and put back in `href`.
    fn read(target: &str, sockets: bool) -> Result<Address, Unread> {
        let scheme = target.split(':').next().unwrap_or("").to_ascii_lowercase();
        let socket = sockets && matches!(scheme.as_str(), "ws" | "wss");
        let readable = if socket {
            format!("http{}", &target[2..])
        } else {
            target.to_string()
        };
        let mut href = browser_url(&readable, true).map_err(|error| {
            // The two refusals of `browser_url` are told apart by their words.
            if error.message.starts_with("Provide ") {
                Unread::Invalid
            } else {
                Unread::Denied
            }
        })?;
        let (scheme, rest) = href.split_once("://").ok_or(Unread::Invalid)?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        // An empty user and password stay out of `host`.
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host, written_port) = match authority.rfind(':') {
            Some(colon) if !authority[colon..].contains(']') => {
                (&authority[..colon], authority[colon + 1..].parse().ok())
            }
            _ => (authority, None),
        };
        let mut path = rest.split('#').next().unwrap_or("");
        // `search` is empty for a lone `?`.
        if path.find('?').is_some_and(|mark| mark + 1 == path.len()) {
            path = &path[..path.len() - 1];
        }
        let port = written_port.unwrap_or(if scheme == "https" { 443 } else { 80 });
        let (authority, host, path) = (authority.to_string(), host.to_string(), path.to_string());
        if socket {
            href.replace_range(..4, "ws");
        }
        Ok(Address {
            href,
            authority,
            host,
            written_port,
            port,
            path,
        })
    }
}

/// One plain request: checks it, sends it on and brings the answer back.
fn request(
    shared: &Shared,
    head: &Head<RequestLine>,
    framing: Framing,
    client: &mut Client<'_>,
) -> Then {
    let stream = client.stream;
    let method = head.line.method.as_str();
    let head_request = method == "HEAD";
    let close = head
        .get("connection")
        .is_some_and(|value| http::has_token(value, b"close"));
    let mut body = Body::new(framing);
    let deadline = Instant::now() + REQUEST_TIME;
    // Answers without going anywhere, and reads past the body.
    let answer =
        |client: &mut Client<'_>, body: &mut Body, status: u16, extra: &str, text: &str| {
            let reply = http::own_response(status, extra, text, close, head_request);
            if !send(client.stream, &reply, shared.idle, None) {
                return Then::Cut;
            }
            if close {
                return Then::Finish;
            }
            loop {
                match client.piece(body, deadline) {
                    Ok(Some(_)) => {}
                    Ok(None) => return Then::Next,
                    Err(()) => return Then::Cut,
                }
            }
        };

    if head.get("host").is_none() {
        let reply = http::no_host_response(head_request);
        let _ = send(stream, &reply, shared.idle, None);
        return Then::Finish;
    }
    if let Some(expect) = head.get("expect") {
        if !http::expects_continue(expect) {
            return answer(client, &mut body, 417, "", "");
        }
        if !send(stream, b"HTTP/1.1 100 Continue\r\n\r\n", shared.idle, None) {
            return Then::Cut;
        }
    }
    if !authorized(shared, head) {
        return answer(client, &mut body, 407, CHALLENGE, UNAUTHORIZED);
    }
    let address = match Address::read(&head.line.target, false) {
        Ok(address) => address,
        Err(Unread::Invalid) => return answer(client, &mut body, 400, "", ""),
        Err(Unread::Denied) => return answer(client, &mut body, 403, "", DENIED),
    };
    if !address.href.starts_with("http:") || address.port == 0 || !(shared.allowed)(&address.href) {
        return answer(client, &mut body, 403, "", DENIED);
    }
    let Some(target) = shared.permitted(&address) else {
        return answer(client, &mut body, 403, "", DENIED);
    };
    let Ok(upstream) = TcpStream::connect_timeout(&target, shared.idle) else {
        return answer(client, &mut body, 502, "", UNAVAILABLE);
    };
    let upstream = Arc::new(upstream);
    let Some(_tracked) = shared.track(&upstream) else {
        return Then::Cut;
    };
    let wait = write_wait(Platform::current(), shared.idle);
    if upstream.set_read_timeout(Some(POLL)).is_err()
        || upstream.set_write_timeout(Some(wait)).is_err()
    {
        return Then::Cut;
    }
    let server = Activity::new();

    let mut forwarded = http::forwarded_head(head, &address.authority, &address.path);
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let responder = thread::Builder::new().spawn_scoped(scope, || {
            let then = respond(shared.idle, &server, &upstream, stream, head_request, close);
            done.store(true, Ordering::SeqCst);
            // Frees a write of the body that the server no longer reads.
            cut(&upstream);
            then
        });
        let Ok(responder) = responder else {
            return Then::Cut;
        };
        // The client first: the thread reading the server would answer 502 to one that is
        // still there when its server goes.
        let abandon = || {
            cut(stream);
            cut(&upstream);
        };
        // The head goes with the first piece of the body, so a body that cannot be read
        // from its start sends nothing on.
        if matches!(framing, Framing::None | Framing::Length(0)) {
            let _ = send(&upstream, &forwarded, shared.idle, Some(&server));
            forwarded.clear();
        }
        let mut sending = true;
        loop {
            match client.piece(&mut body, deadline) {
                Ok(Some(piece)) if sending => {
                    if framing == Framing::Chunked {
                        http::push_chunk(&mut forwarded, &piece);
                    } else {
                        forwarded.extend_from_slice(&piece);
                    }
                    // A server that stopped reading may still have answered.
                    sending = send(&upstream, &forwarded, shared.idle, Some(&server));
                    forwarded.clear();
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(()) => {
                    abandon();
                    break;
                }
            }
        }
        if sending && body.done() && framing == Framing::Chunked {
            forwarded.extend_from_slice(b"0\r\n\r\n");
            let _ = send(&upstream, &forwarded, shared.idle, Some(&server));
        }
        // A client that goes away ends the request to the server.
        while !done.load(Ordering::SeqCst) {
            if client.buffer.len() > MAX_AHEAD {
                thread::sleep(POLL);
            } else if matches!(client.fill(), Arrived::End) && !done.load(Ordering::SeqCst) {
                abandon();
                break;
            }
        }
        responder.join().unwrap_or(Then::Cut)
    })
}

/// Reads the server's answer and passes it to the client.
fn respond(
    limit: Duration,
    server: &Activity,
    upstream: &TcpStream,
    client: &TcpStream,
    head_request: bool,
    close: bool,
) -> Then {
    let mut buffer = Vec::new();
    // `Nothing` when the connection has carried nothing for too long.
    let more = |buffer: &mut Vec<u8>| loop {
        match read_some(upstream, buffer) {
            Arrived::Bytes => {
                server.touch();
                return Arrived::Bytes;
            }
            Arrived::Nothing if server.idle() < limit => {}
            other => return other,
        }
    };
    // A client that takes what it is sent keeps the server's connection alive.
    let pass = |bytes: &[u8]| send(client, bytes, limit, Some(server));
    let unavailable = || {
        let reply = http::own_response(502, "", UNAVAILABLE, close, head_request);
        match pass(&reply) {
            true if close => Then::Finish,
            true => Then::Next,
            false => Then::Cut,
        }
    };
    let head = loop {
        match http::response_head(&mut buffer) {
            // 100, 102 and 103 only announce the answer.
            Ok(Some(head)) if matches!(head.line.status, 100 | 102 | 103) => {}
            Ok(Some(head)) if head.line.status >= 200 => break head,
            Ok(None) if matches!(more(&mut buffer), Arrived::Bytes) => {}
            _ => return unavailable(),
        }
    };
    let Ok(framing) = head.framing() else {
        return unavailable();
    };
    let bodiless = head_request || matches!(head.line.status, 204 | 304);
    let mut body = match framing {
        _ if bodiless => Body::new(Framing::None),
        Framing::None => Body::until_close(),
        other => Body::new(other),
    };
    let relayed = http::relayed_head(&head, bodiless, close);
    let mut out = relayed.bytes;
    loop {
        let piece = body.take(&mut buffer);
        let failed = piece.is_err();
        let piece = piece.unwrap_or_default();
        if relayed.chunked && !piece.is_empty() {
            http::push_chunk(&mut out, &piece);
        } else {
            out.extend_from_slice(&piece);
        }
        // What has arrived is passed on, but a body cut short must not look whole.
        if (!out.is_empty() && !pass(&out)) || failed {
            cut(client);
            return Then::Cut;
        }
        out.clear();
        if body.done() {
            break;
        }
        match more(&mut buffer) {
            Arrived::Bytes => {}
            Arrived::End if body.ends_with_the_connection() => break,
            _ => {
                cut(client);
                return Then::Cut;
            }
        }
    }
    if relayed.chunked && !pass(b"0\r\n\r\n") {
        return Then::Cut;
    }
    if relayed.closes {
        let _ = client.shutdown(Shutdown::Write);
        Then::Finish
    } else {
        Then::Next
    }
}

/// The port a `CONNECT` asks for, and 443 when it names none. Its target is read as an `http:`
/// address, as in the reference, and `written` is missing there for port 80 as well; the
/// reference then goes to 443.
fn tunnel_port(target: &str, written: Option<u16>) -> u16 {
    written.unwrap_or_else(|| {
        let authority = target.split(['/', '?', '#']).next().unwrap_or("");
        let port = authority.rsplit_once(':').map(|(_, port)| port.parse());
        if port == Some(Ok(80)) { 80 } else { 443 }
    })
}

/// An HTTPS `CONNECT` or a socket upgrade: bytes go both ways until a side closes.
fn tunnel(shared: &Shared, head: &Head<RequestLine>, mut client: Client<'_>) {
    let stream = client.stream;
    let websocket = head.line.method != "CONNECT";
    let refuse = |status: &str, extra: &str| {
        let reply = format!("HTTP/1.1 {status}\r\n{extra}Connection: close\r\n\r\n");
        if send(stream, reply.as_bytes(), shared.idle, None) {
            finish(stream);
        }
    };
    if !authorized(shared, head) {
        return refuse("407 Proxy Authentication Required", CHALLENGE);
    }
    let target = if websocket {
        head.line.target.clone()
    } else {
        format!("http://{}", head.line.target)
    };
    // The parser has refused what the reference looks for here: CR, LF, NUL and bad header
    // names.
    let mut address = match Address::read(&target, websocket) {
        Ok(address) => address,
        Err(Unread::Invalid) => return,
        Err(Unread::Denied) => return refuse("403 Forbidden", ""),
    };
    if !websocket {
        address.port = tunnel_port(&head.line.target, address.written_port);
    }
    if !(shared.allowed)(&address.href) || address.port == 0 {
        return refuse("403 Forbidden", "");
    }
    let Some(target) = shared.permitted(&address) else {
        return refuse("403 Forbidden", "");
    };
    // The client may have gone while the name was resolved.
    if client.has_left() {
        return;
    }
    let Ok(upstream) = TcpStream::connect_timeout(&target, shared.idle) else {
        return;
    };
    let upstream = Arc::new(upstream);
    let Some(_tracked) = shared.track(&upstream) else {
        return;
    };
    let wait = write_wait(Platform::current(), shared.idle);
    if upstream.set_read_timeout(Some(POLL)).is_err()
        || upstream.set_write_timeout(Some(wait)).is_err()
    {
        return;
    }
    let server = Activity::new();
    let abandon = || {
        cut(&upstream);
        cut(stream);
    };
    let opened = if websocket {
        // What already followed the request goes with it, in one write as Node's does.
        let mut request = http::upgrade_head(head, &address.path);
        request.append(&mut client.buffer);
        send(&upstream, &request, shared.idle, Some(&server))
    } else {
        let reply = b"HTTP/1.1 200 Connection Established\r\n\r\n";
        send(stream, reply, shared.idle, None)
    };
    if !opened {
        return abandon();
    }
    let server_done = AtomicBool::new(false);
    thread::scope(|scope| {
        let back = thread::Builder::new().spawn_scoped(scope, || {
            let mut buffer = Vec::new();
            loop {
                match read_some(&upstream, &mut buffer) {
                    Arrived::Bytes => {
                        server.touch();
                        if !send(stream, &buffer, shared.idle, Some(&server)) {
                            break abandon();
                        }
                        buffer.clear();
                    }
                    Arrived::Nothing if server.idle() < shared.idle => {}
                    Arrived::Nothing => break abandon(),
                    Arrived::End => {
                        cut(&upstream);
                        let _ = stream.shutdown(Shutdown::Write);
                        break;
                    }
                }
            }
            server_done.store(true, Ordering::SeqCst);
        });
        if back.is_err() {
            return abandon();
        }
        let mut linger = None;
        loop {
            if !client.buffer.is_empty() {
                if !send(&upstream, &client.buffer, shared.idle, Some(&server)) {
                    break abandon();
                }
                client.buffer.clear();
            }
            match client.fill() {
                Arrived::Bytes => {}
                Arrived::End => {
                    // The server may still have something to say.
                    let _ = upstream.shutdown(Shutdown::Write);
                    break;
                }
                Arrived::Nothing if server_done.load(Ordering::SeqCst) => {
                    let since = *linger.get_or_insert_with(Instant::now);
                    if since.elapsed() > KEEP_ALIVE {
                        break abandon();
                    }
                }
                Arrived::Nothing => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn private_and_loopback_ranges_are_told_from_the_rest() {
        // Address, loopback, private or metadata.
        let table = [
            ("127.0.0.1", true, true),
            ("127.255.255.254", true, true),
            ("::1", true, true),
            ("::ffff:127.0.0.1", true, true),
            ("::ffff:127.9.9.9", true, true),
            ("0.0.0.0", false, true),
            ("0.255.255.255", false, true),
            ("1.0.0.1", false, false),
            ("9.255.255.255", false, false),
            ("10.0.0.0", false, true),
            ("10.255.255.255", false, true),
            ("11.0.0.0", false, false),
            ("100.63.255.255", false, false),
            ("100.64.0.0", false, true),
            ("100.127.255.255", false, true),
            ("100.128.0.0", false, false),
            ("126.255.255.255", false, false),
            ("128.0.0.0", false, false),
            ("169.253.255.255", false, false),
            ("169.254.0.0", false, true),
            ("169.254.169.254", false, true),
            ("169.255.0.0", false, false),
            ("172.15.255.255", false, false),
            ("172.16.0.0", false, true),
            ("172.31.255.255", false, true),
            ("172.32.0.0", false, false),
            ("192.167.255.255", false, false),
            ("192.168.0.0", false, true),
            ("192.168.255.255", false, true),
            ("192.169.0.0", false, false),
            ("8.8.8.8", false, false),
            ("::", false, true),
            ("::ffff:10.0.0.1", false, true),
            ("::ffff:192.168.1.1", false, true),
            ("::ffff:169.254.169.254", false, true),
            ("::ffff:8.8.8.8", false, false),
            ("fbff::1", false, false),
            ("fc00::", false, true),
            ("fd00:ec2::254", false, true),
            ("fdff:ffff::1", false, true),
            ("fe00::1", false, false),
            ("fe7f::1", false, false),
            ("fe80::1", false, true),
            ("febf::1", false, true),
            ("fec0::1", false, true),
            ("192.0.0.1", false, true),
            ("192.0.0.192", false, true),
            ("192.0.1.1", false, false),
            ("198.18.0.1", false, false),
            ("168.63.129.16", false, true),
            ("168.63.129.17", false, false),
            ("223.255.255.255", false, false),
            ("224.0.0.1", false, true),
            ("239.255.255.250", false, true),
            ("240.0.0.1", false, true),
            ("255.255.255.255", false, true),
            ("::10.0.0.1", false, true),
            ("::127.0.0.1", false, true),
            ("::8.8.8.8", false, false),
            ("64:ff9b::10.0.0.1", false, true),
            ("64:ff9b::169.254.169.254", false, true),
            ("64:ff9b::127.0.0.1", false, true),
            ("64:ff9b::8.8.8.8", false, false),
            ("64:ff9b:1::808:808", false, true),
            ("64:ff9b:2::a00:1", false, false),
            ("2002:a00:1::1", false, true),
            ("2002:7f00:1::1", false, true),
            ("2002:808:808::1", false, false),
            ("2001:0:4136:e378:8000:63bf:3fff:fdd2", false, true),
            ("2001:4860:4860::8888", false, false),
            ("ff02::1", false, true),
            ("2001:db8::1", false, false),
        ];
        for (address, loopback, private) in table {
            assert_eq!(is_loopback_ip(ip(address)), loopback, "{address}");
            assert_eq!(is_private_or_metadata_ip(ip(address)), private, "{address}");
        }
    }

    #[test]
    fn a_tunnel_goes_to_the_port_it_was_asked_for() {
        for (target, port) in [
            ("host", 443),
            ("host:80", 80),
            ("host:80/a?b", 80),
            ("host:443", 443),
            ("host:8080", 8080),
            ("[2001:4860::80]", 443),
            ("[2001:4860::80]:80", 80),
        ] {
            let address = Address::read(&format!("http://{target}"), false);
            let written = address.ok().unwrap().written_port;
            assert_eq!(tunnel_port(target, written), port, "{target}");
        }
    }

    /// A proxy whose names resolve to `answers`, one after another, and then not at all.
    fn resolving(answers: &[&[&str]]) -> (BrowserProxy, Arc<AtomicUsize>) {
        let answers: Vec<Vec<IpAddr>> = answers
            .iter()
            .map(|answer| answer.iter().map(|address| ip(address)).collect())
            .collect();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let proxy = BrowserProxy::launch(
            Arc::new(|_: &str| true),
            Box::new(move |_| {
                answers
                    .get(count.fetch_add(1, Ordering::SeqCst))
                    .cloned()
                    .ok_or_else(|| io::Error::other("no such name"))
            }),
            UPSTREAM_IDLE,
        )
        .unwrap();
        (proxy, asked)
    }

    fn permitted(proxy: &BrowserProxy, url: &str) -> Option<SocketAddr> {
        let address = Address::read(url, false).ok().unwrap();
        proxy.shared.permitted(&address)
    }

    #[test]
    fn a_name_is_resolved_once_and_the_first_address_of_that_answer_is_used() {
        let (proxy, asked) = resolving(&[&["203.0.113.7", "203.0.113.8"], &["127.0.0.1"]]);
        let found = permitted(&proxy, "http://app.test:81/");
        assert_eq!(found, Some("203.0.113.7:81".parse().unwrap()));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // The next request asks again, and the name now points at this machine.
        assert_eq!(permitted(&proxy, "http://app.test:81/"), None);
    }

    #[test]
    fn one_private_address_among_the_answers_refuses_the_name() {
        for address in [
            "127.0.0.1",
            "::1",
            "10.1.2.3",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "fe80::1",
            "fd00:ec2::254",
            "::ffff:192.168.0.1",
        ] {
            let (proxy, _) = resolving(&[&["203.0.113.7", address]]);
            assert_eq!(permitted(&proxy, "http://app.test/"), None, "{address}");
        }
        for answers in [&[][..], &[&[][..]]] {
            let (proxy, _) = resolving(answers);
            assert_eq!(permitted(&proxy, "http://app.test/"), None);
        }
    }

    #[test]
    fn a_loopback_name_may_be_this_machine_but_not_the_proxy_itself() {
        let (proxy, _) = resolving(&[&["::1", "127.0.0.1"], &["127.0.0.1"], &["127.0.0.1"]]);
        let found = permitted(&proxy, "http://localhost:81/");
        assert_eq!(found, Some("[::1]:81".parse().unwrap()));
        let own = proxy.shared.port;
        assert_eq!(permitted(&proxy, &format!("http://localhost:{own}/")), None);
        // Another name for this machine is no loopback name.
        assert_eq!(permitted(&proxy, &format!("http://app.test:{own}/")), None);
    }

    /// The request goes to the address that was checked, not to what the name says next.
    #[test]
    fn a_request_connects_to_the_address_that_was_checked() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (proxy, asked) = resolving(&[&["127.0.0.1"], &["203.0.113.7"]]);
        let request = format!(
            "GET http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\nProxy-Authorization: Basic {}\r\n\r\n",
            proxy.shared.token
        );
        let mut client = TcpStream::connect(("127.0.0.1", proxy.shared.port)).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let mut start = [0; 16];
        server.read_exact(&mut start).unwrap();
        assert_eq!(&start, b"GET / HTTP/1.1\r\n");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_name_that_does_not_resolve_is_refused() {
        let (proxy, _) = resolving(&[]);
        let request = format!(
            "GET http://nowhere.test/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\nProxy-Authorization: Basic {}\r\n\r\n",
            proxy.shared.token
        );
        let mut client = TcpStream::connect(("127.0.0.1", proxy.shared.port)).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{answer}");
        assert!(answer.contains(DENIED), "{answer}");
    }

    #[test]
    fn port_eighty_is_not_written_and_so_a_connect_to_it_reads_as_no_port() {
        let read = |url: &str| Address::read(url, true).ok().unwrap();
        assert_eq!(read("http://host:80").written_port, None);
        assert_eq!(read("http://host:81").written_port, Some(81));
        assert_eq!(read("ws://host:80/a").port, 80);
        assert_eq!(read("wss://host/a").port, 443);
        assert_eq!(read("wss://host/a").href, "wss://host/a");
        assert_eq!(read("http://[::1]:81/").host, "[::1]");
    }

    /// The limit these tests use in place of thirty seconds.
    const SHORT: Duration = Duration::from_secs(1);

    fn short_limit(resolve: Resolver) -> BrowserProxy {
        BrowserProxy::launch(Arc::new(|_: &str| true), resolve, SHORT).unwrap()
    }

    fn no_names() -> Resolver {
        Box::new(|_| Err(io::Error::other("no such name")))
    }

    fn listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// A client that has sent `first`, a request line with `{P}` for the credentials.
    fn asking(proxy: &BrowserProxy, first: &str) -> TcpStream {
        let mut client = TcpStream::connect(("127.0.0.1", proxy.shared.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let auth = format!("Proxy-Authorization: Basic {}", proxy.shared.token);
        client
            .write_all(first.replace("{P}", &auth).as_bytes())
            .unwrap();
        client
    }

    fn tunnel_to(proxy: &BrowserProxy, port: u16) -> TcpStream {
        asking(
            proxy,
            &format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n{{P}}\r\n\r\n"),
        )
    }

    fn opened(client: &mut TcpStream) {
        let mut reply = [0; 39];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"HTTP/1.1 200 Connection Established\r\n\r\n");
    }

    /// Writes until the connection fails, and says after how long; `None` when it still
    /// stands after ten seconds. A receiver, so that a test fails and does not hang.
    fn flood(mut stream: TcpStream) -> mpsc::Receiver<Option<Duration>> {
        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let begun = Instant::now();
            stream
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let bytes = vec![b'x'; 64 * 1024];
            let took = loop {
                match stream.write(&bytes) {
                    Ok(_) if begun.elapsed() < Duration::from_secs(10) => {}
                    Err(error)
                        if !matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        break Some(begun.elapsed());
                    }
                    _ => break None,
                }
            };
            let _ = done.send(took);
        });
        outcome
    }

    /// Whether the flooded connection ended.
    fn ended(flood: mpsc::Receiver<Option<Duration>>) -> bool {
        matches!(flood.recv_timeout(Duration::from_secs(12)), Ok(Some(_)))
    }

    #[test]
    fn an_upload_longer_than_the_limit_is_not_cut() {
        let (listener, port) = listener();
        let server = thread::spawn(move || {
            let (mut server, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut chunk = [0; 1024];
            while !got.ends_with(b"0123456789") {
                let count = server.read(&mut chunk).unwrap();
                assert!(count > 0, "the upload was cut");
                got.extend_from_slice(&chunk[..count]);
            }
            server
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            server
        });
        let proxy = short_limit(no_names());
        let request = format!(
            "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n{{P}}\r\n\r\n"
        );
        let mut client = asking(&proxy, &request);
        for digit in b"0123456789" {
            thread::sleep(Duration::from_millis(300));
            client.write_all(&[*digit]).unwrap();
        }
        let mut reply = [0; 15];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"HTTP/1.1 200 OK");
        server.join().unwrap();
    }

    #[test]
    fn a_tunnel_used_in_one_direction_only_stays_open() {
        for upwards in [true, false] {
            let (listener, port) = listener();
            let proxy = short_limit(no_names());
            let mut client = tunnel_to(&proxy, port);
            let (mut server, _) = listener.accept().unwrap();
            server
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            opened(&mut client);
            let (from, to) = if upwards {
                (&mut client, &mut server)
            } else {
                (&mut server, &mut client)
            };
            for byte in 0..10 {
                thread::sleep(Duration::from_millis(300));
                from.write_all(&[byte]).unwrap();
                let mut got = [0];
                to.read_exact(&mut got).unwrap();
                assert_eq!(got, [byte], "upwards: {upwards}");
            }
        }
    }

    #[test]
    fn a_client_that_never_reads_is_given_up() {
        let (listener, port) = listener();
        let proxy = short_limit(no_names());
        let request = format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\n{{P}}\r\n\r\n");
        let _client = asking(&proxy, &request);
        let (mut server, _) = listener.accept().unwrap();
        server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        assert!(ended(flood(server)), "the server's connection still stands");
    }

    #[test]
    fn a_server_that_never_reads_an_upload_is_given_up() {
        let (listener, port) = listener();
        let proxy = short_limit(no_names());
        let request = format!(
            "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000000\r\n{{P}}\r\n\r\n"
        );
        let mut client = asking(&proxy, &request);
        let writing = flood(client.try_clone().unwrap());
        let _server = listener.accept().unwrap();
        let mut reply = [0; 24];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"HTTP/1.1 502 Bad Gateway");
        drop(proxy);
        ended(writing);
    }

    #[test]
    fn a_tunnel_where_neither_side_reads_is_given_up() {
        let (listener, port) = listener();
        let proxy = short_limit(no_names());
        let mut client = tunnel_to(&proxy, port);
        let (server, _) = listener.accept().unwrap();
        opened(&mut client);
        let up = flood(client);
        let down = flood(server);
        assert!(ended(up), "the client's side still stands");
        assert!(ended(down), "the server's side still stands");
    }

    #[test]
    fn a_slow_client_gets_all_of_an_answer_that_takes_longer_than_the_limit() {
        let (listener, port) = listener();
        let proxy = short_limit(no_names());
        let request = format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\n{{P}}\r\n\r\n");
        let mut client = asking(&proxy, &request);
        let (mut server, _) = listener.accept().unwrap();
        let size = 8 << 20;
        let sending = thread::spawn(move || {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n");
            server.write_all(head.as_bytes()).unwrap();
            server.write_all(&vec![b'x'; size]).unwrap();
            server
        });
        let begun = Instant::now();
        let mut got = 0;
        let mut chunk = vec![0; 256 * 1024];
        while got < size {
            thread::sleep(Duration::from_millis(60));
            let count = client.read(&mut chunk).unwrap();
            assert!(count > 0, "cut after {got} bytes");
            got += count;
        }
        assert!(begun.elapsed() > SHORT, "{:?}", begun.elapsed());
        sending.join().unwrap();
    }

    /// A resolver that answers this machine once the returned sender is used or dropped.
    fn held() -> (Resolver, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (asked, was_asked) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let resolve: Resolver = Box::new(move |_| {
            let _ = asked.send(());
            let _ = released.lock().unwrap().recv();
            Ok(vec![ip("127.0.0.1")])
        });
        (resolve, was_asked, release)
    }

    fn nobody_came(listener: &TcpListener) -> bool {
        listener.set_nonblocking(true).unwrap();
        thread::sleep(Duration::from_millis(500));
        listener.accept().is_err()
    }

    #[test]
    fn no_connection_is_made_for_a_tunnel_whose_client_has_left() {
        for early in ["", "bytes sent before leaving"] {
            let (listener, port) = listener();
            let (resolve, was_asked, release) = held();
            let proxy = short_limit(resolve);
            let request = format!("CONNECT localhost:{port} HTTP/1.1\r\n{{P}}\r\n\r\n{early}");
            let client = asking(&proxy, &request);
            was_asked.recv().unwrap();
            drop(client);
            thread::sleep(Duration::from_millis(100));
            release.send(()).unwrap();
            assert!(nobody_came(&listener), "{early:?}");
        }
    }

    #[test]
    fn no_connection_starts_after_closing() {
        for tunnel in [true, false] {
            let (listener, port) = listener();
            let (resolve, was_asked, release) = held();
            let proxy = short_limit(resolve);
            let request = if tunnel {
                format!("CONNECT localhost:{port} HTTP/1.1\r\n{{P}}\r\n\r\n")
            } else {
                format!("GET http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\n{{P}}\r\n\r\n")
            };
            let _client = asking(&proxy, &request);
            was_asked.recv().unwrap();
            proxy.close();
            release.send(()).unwrap();
            assert!(nobody_came(&listener), "tunnel: {tunnel}");
        }
    }

    #[test]
    fn a_body_that_cannot_be_read_gets_no_answer_of_any_kind() {
        let proxy = short_limit(no_names());
        for attempt in 0..300 {
            let (listener, port) = listener();
            let request = format!(
                "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n{{P}}\r\n\r\nzz\r\n"
            );
            let mut client = asking(&proxy, &request);
            let mut got = Vec::new();
            let _ = client.read_to_end(&mut got);
            assert_eq!(String::from_utf8_lossy(&got), "", "attempt {attempt}");
            drop(listener);
        }
    }
}
