//! The browser proxy against what the reference's proxy did with the same bytes, recorded in
//! `golden/agent/browser_proxy.json`, and what must hold for any bytes.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Deserialize;
use ubume_agent::browser::proxy::BrowserProxy;
use ubume_core::computer_use::browser::is_loopback_url;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Case {
    name: String,
    allow: Option<String>,
    send: Vec<String>,
    #[serde(default, rename = "halfClose")]
    half_close: bool,
    upstream: Option<Script>,
    expect: Outcome,
}

#[derive(Deserialize, Clone, Default)]
struct Script {
    respond: Option<String>,
    after: Option<String>,
    #[serde(default)]
    end: bool,
    #[serde(default)]
    echo: bool,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
struct Outcome {
    got: String,
    closed: bool,
    upstream: Vec<String>,
    asked: Vec<String>,
}

/// Requests Node passes on and this proxy does not: each ends the connection with nothing
/// said and nothing sent to a server.
const REFUSED: [&str; 10] = [
    "hostile: an encoding before chunked",
    "hostile: a chunk extension",
    "hostile: two spaces after the method",
    "hostile: version 1.0",
    "hostile: version 2.0",
    "hostile: no version",
    "tunnel: a body announced",
    "tunnel: chunks announced",
    "tunnel: the path of the target is judged",
    "upgrade: a body announced",
];

/// Where the reference leaves a client waiting, or finishes a body that was cut short so
/// that it looks whole. Here the connection is cut.
const CUT_SHORT: [(&str, &str); 4] = [
    ("response: a blank after a chunk size", ""),
    ("response: less than the length", "abc"),
    ("response: a chunk cut short", "ab"),
    ("response: a bad chunk size", ""),
];

/// Refused here before the predicate is asked: an encoding the proxy does not read, and an
/// address with a user in it.
const NOT_ASKED: [&str; 3] = [
    "hostile: another encoding",
    "tunnel: a user in the target",
    "upgrade: a user in the address",
];

/// Latin-1 text, as the golden holds bytes.
fn bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).expect("a byte"))
        .collect()
}

fn text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// Joins the chunks of every chunked message, since how a body is cut into chunks depends on
/// how its bytes arrived.
fn joined(stream: &str) -> String {
    let mut out = String::new();
    let mut rest = stream;
    while let Some(end) = rest.find("\r\n\r\n") {
        let (head, after) = rest.split_at(end + 4);
        out.push_str(head);
        rest = after;
        if !head.to_lowercase().contains("transfer-encoding: ") || head.starts_with("HEAD ") {
            continue;
        }
        while let Some(line) = rest.find("\r\n") {
            let Ok(size) = usize::from_str_radix(&rest[..line], 16) else {
                break;
            };
            let data = line + 2;
            if rest.len() < data + size + 2 {
                break;
            }
            out.push_str(&rest[data..data + size]);
            rest = &rest[data + size + 2..];
            if size == 0 {
                out.push_str("<end>");
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn normalized(mut outcome: Outcome) -> Outcome {
    outcome.got = joined(&outcome.got);
    outcome.upstream = outcome
        .upstream
        .iter()
        .filter(|received| !received.is_empty())
        .map(|received| joined(received))
        .collect();
    outcome
}

/// A server behind the proxy that does what a case's script says.
struct Server {
    port: u16,
    received: Arc<Mutex<Vec<Vec<u8>>>>,
    accepted: Arc<AtomicUsize>,
}

fn server(script: Script) -> Server {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let accepted = Arc::new(AtomicUsize::new(0));
    let (log, count) = (Arc::clone(&received), Arc::clone(&accepted));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            count.fetch_add(1, Ordering::SeqCst);
            let index = {
                let mut log = log.lock().unwrap();
                log.push(Vec::new());
                log.len() - 1
            };
            let (script, log) = (script.clone(), Arc::clone(&log));
            thread::spawn(move || {
                let mut answered = false;
                let mut chunk = [0; 65536];
                if script.after.as_deref() == Some("") {
                    answered = true;
                    let respond = script.respond.as_deref().unwrap_or("");
                    let _ = stream.write_all(&bytes(respond));
                    if script.end {
                        let _ = stream.shutdown(Shutdown::Write);
                    }
                }
                loop {
                    let count = match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => count,
                    };
                    let so_far = {
                        let mut log = log.lock().unwrap();
                        log[index].extend_from_slice(&chunk[..count]);
                        text(&log[index])
                    };
                    let was_answered = answered;
                    if let Some(respond) = &script.respond
                        && !answered
                        && so_far.contains(script.after.as_deref().unwrap_or("\r\n\r\n"))
                    {
                        answered = true;
                        let _ = stream.write_all(&bytes(respond));
                        if script.end {
                            let _ = stream.shutdown(Shutdown::Write);
                        }
                    }
                    let mut fresh = &chunk[..count];
                    if script.respond.is_some() && !was_answered {
                        // What follows the head is echoed however the two were split.
                        let mark = script.after.as_deref().unwrap_or("\r\n\r\n");
                        let past = so_far
                            .find(mark)
                            .map_or(0, |at| so_far.len() - at - mark.len());
                        fresh = &chunk[count - past.min(count)..count];
                    }
                    if script.echo && !fresh.is_empty() {
                        let _ = stream.write_all(&[b"echo:".as_slice(), fresh].concat());
                    }
                }
            });
        }
    });
    Server {
        port,
        received,
        accepted,
    }
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap().port()
}

fn token(username: &str, password: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
}

fn port_of(proxy: &BrowserProxy) -> u16 {
    proxy.url().rsplit(':').next().unwrap().parse().unwrap()
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    stream
}

/// Reads until the other side closes or has been quiet for `quiet`.
fn read(stream: &mut TcpStream, got: &mut Vec<u8>, quiet: Duration) -> bool {
    let mut last = Instant::now();
    let mut chunk = [0; 65536];
    while last.elapsed() < quiet {
        match stream.read(&mut chunk) {
            Ok(0) => return true,
            Ok(count) => {
                got.extend_from_slice(&chunk[..count]);
                last = Instant::now();
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return true,
        }
    }
    false
}

fn run(case: &Case) -> Outcome {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let allow = case.allow.clone().unwrap_or_else(|| "any".into());
    let log = Arc::clone(&asked);
    let proxy = BrowserProxy::start(Arc::new(move |url: &str| {
        log.lock().unwrap().push(url.to_string());
        allow == "any" || (allow == "loopback" && is_loopback_url(url))
    }))
    .unwrap();
    let server = server(case.upstream.clone().unwrap_or_default());
    let (own, served, unserved) = (port_of(&proxy), server.port, closed_port());
    let auth = token(proxy.username(), proxy.password());
    let mut wrong = proxy.password().to_string();
    let last = wrong.pop().unwrap();
    wrong.push(if last == '0' { '1' } else { '0' });
    let fill = |piece: &str| {
        piece
            .replace("{AUTH}", &auth)
            .replace("{WRONG}", &token(proxy.username(), &wrong))
            .replace("{SHORT}", &token(proxy.username(), "x"))
            .replace("{P}", &own.to_string())
            .replace("{U}", &served.to_string())
            .replace("{C}", &unserved.to_string())
    };
    let unfill = |value: &str| {
        let value = value
            .replace(&auth, "{AUTH}")
            .replace(&own.to_string(), "{P}")
            .replace(&served.to_string(), "{U}")
            .replace(&unserved.to_string(), "{C}");
        value
            .split('\n')
            .map(|line| {
                if line.starts_with("Date: ") && !line.contains("Mon, 01 Jan 2001") {
                    "Date: {DATE}\r"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let mut client = connect(own);
    let mut got = Vec::new();
    let mut closed = false;
    for piece in &case.send {
        if !closed {
            let _ = client.write_all(&bytes(&fill(piece)));
        }
        closed |= read(&mut client, &mut got, Duration::from_millis(150));
    }
    if case.half_close {
        let _ = client.shutdown(Shutdown::Write);
    }
    if !closed {
        closed = read(&mut client, &mut got, Duration::from_millis(500));
    }
    proxy.close();
    let received = server.received.lock().unwrap().clone();
    Outcome {
        got: unfill(&text(&got)),
        closed,
        upstream: received.iter().map(|part| unfill(&text(part))).collect(),
        asked: asked
            .lock()
            .unwrap()
            .iter()
            .map(|url| unfill(url))
            .collect(),
    }
}

#[test]
fn answers_and_sends_on_what_the_reference_does() {
    let cases: Vec<Case> = load_golden("agent", "browser_proxy.json");
    for name in REFUSED
        .iter()
        .chain(&NOT_ASKED)
        .chain(CUT_SHORT.iter().map(|(name, _)| name))
    {
        assert!(
            cases.iter().any(|case| case.name == *name),
            "no case {name}"
        );
    }
    let next = AtomicUsize::new(0);
    let outcomes: Vec<Mutex<Option<Outcome>>> = cases.iter().map(|_| Mutex::new(None)).collect();
    thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(case) = cases.get(index) else { return };
                    *outcomes[index].lock().unwrap() = Some(run(case));
                }
            });
        }
    });
    let mut report = Report::default();
    for (case, outcome) in cases.iter().zip(outcomes) {
        let got = normalized(outcome.into_inner().unwrap().expect("every case ran"));
        let mut want = normalized(case.expect.clone());
        let name = case.name.as_str();
        if REFUSED.contains(&name) {
            want = Outcome {
                got: String::new(),
                closed: true,
                upstream: Vec::new(),
                asked: got.asked.clone(),
            };
        }
        if NOT_ASKED.contains(&name) {
            want.asked = Vec::new();
        }
        if let Some((_, body)) = CUT_SHORT.iter().find(|(cut, _)| *cut == name) {
            let head = want.got.split("\r\n\r\n").next().unwrap().to_string();
            want.got = format!("{head}\r\n\r\n{body}");
            want.closed = true;
        }
        report.check(|| name.to_string(), got, want);
    }
    report.finish("browser_proxy.json");
}

fn open_proxy() -> BrowserProxy {
    BrowserProxy::start(Arc::new(|_: &str| true)).unwrap()
}

fn authorization(proxy: &BrowserProxy) -> String {
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        token(proxy.username(), proxy.password())
    )
}

fn get(proxy: &BrowserProxy, port: u16, more: &str) -> Vec<u8> {
    format!(
        "GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{}{more}\r\n",
        authorization(proxy)
    )
    .into_bytes()
}

fn answering() -> Server {
    server(Script {
        respond: Some("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".into()),
        ..Script::default()
    })
}

/// What arrives before the connection closes, and whether it did within a few seconds.
fn until_closed(stream: &mut TcpStream) -> (String, bool) {
    let mut got = Vec::new();
    let closed = read(stream, &mut got, Duration::from_secs(5));
    (text(&got), closed)
}

/// Reads until `wanted` has arrived.
fn until(stream: &mut TcpStream, wanted: &str) -> String {
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !text(&got).contains(wanted) {
        assert!(
            Instant::now() < deadline,
            "waiting for {wanted:?}: {:?}",
            text(&got)
        );
        assert!(
            !read(stream, &mut got, Duration::from_millis(50)),
            "closed before {wanted:?}: {:?}",
            text(&got)
        );
    }
    text(&got)
}

#[test]
fn no_connection_is_made_for_a_refused_request() {
    let server = answering();
    let port = server.port;
    let proxy = BrowserProxy::start(Arc::new(|url: &str| !url.contains("refused"))).unwrap();
    let auth = authorization(&proxy);
    let host = format!("Host: 127.0.0.1:{port}\r\n");
    let to = format!("http://127.0.0.1:{port}");
    let wrong = format!(
        "Proxy-Authorization: Basic {}\r\n",
        token(proxy.password(), proxy.username())
    );
    let requests = [
        format!("GET {to}/ HTTP/1.1\r\n{host}\r\n"),
        format!("GET {to}/ HTTP/1.1\r\n{host}{wrong}\r\n"),
        format!("GET {to}/refused HTTP/1.1\r\n{host}{auth}\r\n"),
        format!("GET http://user@127.0.0.1:{port}/ HTTP/1.1\r\n{host}{auth}\r\n"),
        format!("GET https://127.0.0.1:{port}/ HTTP/1.1\r\n{host}{auth}\r\n"),
        format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n{wrong}\r\n"),
        format!("CONNECT user@127.0.0.1:{port} HTTP/1.1\r\n{auth}\r\n"),
        format!("CONNECT 127.0.0.1:{port}/a HTTP/1.1\r\n{auth}\r\n"),
        format!(
            "GET {to}/refused HTTP/1.1\r\n{host}{auth}Connection: Upgrade\r\nUpgrade: x\r\n\r\n"
        ),
        format!(
            "POST {to}/ HTTP/1.1\r\n{host}{auth}Content-Length: 1\r\nContent-Length: 1\r\n\r\na"
        ),
        format!(
            "POST {to}/ HTTP/1.1\r\n{host}{auth}Content-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        ),
        format!("GET {to}/ HTTP/1.1\r\n{host}{auth}X: 1\n\r\n"),
        format!("GET {to}/ HTTP/1.0\r\n{host}{auth}\r\n"),
    ];
    for request in requests {
        let mut client = connect(port_of(&proxy));
        client.write_all(request.as_bytes()).unwrap();
        let mut got = Vec::new();
        read(&mut client, &mut got, Duration::from_millis(200));
        assert!(
            !text(&got).contains(" 200 "),
            "{request:?}: {:?}",
            text(&got)
        );
    }
    assert_eq!(server.accepted.load(Ordering::SeqCst), 0);
    // The server is there to be reached.
    let mut client = connect(port_of(&proxy));
    client.write_all(&get(&proxy, port, "")).unwrap();
    until(&mut client, "ok");
    assert_eq!(server.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn every_run_has_its_own_name_and_password() {
    let (first, second) = (open_proxy(), open_proxy());
    let all = [
        first.username(),
        first.password(),
        second.username(),
        second.password(),
    ];
    for (index, secret) in all.iter().enumerate() {
        assert_eq!(secret.len(), 32);
        assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(!all[index + 1..].contains(secret));
    }
    assert_eq!(first.url(), format!("http://127.0.0.1:{}", port_of(&first)));
}

#[test]
fn closing_ends_open_tunnels_and_gives_the_port_back() {
    for drop_it in [false, true] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = open_proxy();
        let own = port_of(&proxy);
        let mut client = connect(own);
        let request = format!(
            "CONNECT 127.0.0.1:{port} HTTP/1.1\r\n{}\r\n",
            authorization(&proxy)
        );
        client.write_all(request.as_bytes()).unwrap();
        let (mut upstream, _) = listener.accept().unwrap();
        upstream
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        until(&mut client, "200 Connection Established\r\n\r\n");
        client.write_all(b"ping").unwrap();
        until(&mut upstream, "ping");
        // A second connection that has sent nothing.
        let mut idle = connect(own);
        thread::sleep(Duration::from_millis(100));
        let begun = Instant::now();
        if drop_it {
            drop(proxy);
        } else {
            proxy.close();
            proxy.close();
        }
        assert!(
            begun.elapsed() < Duration::from_secs(2),
            "{:?}",
            begun.elapsed()
        );
        assert!(until_closed(&mut client).1);
        assert!(until_closed(&mut upstream).1);
        assert!(until_closed(&mut idle).1);
        TcpListener::bind((Ipv4Addr::LOCALHOST, own)).expect("the port is free");
    }
}

#[test]
fn three_hundred_connections_at_once_are_all_answered() {
    // All ends of all connections are in this one process.
    ubume_core::raise_open_files_limit();
    let server = answering();
    let proxy = open_proxy();
    let request = get(&proxy, server.port, "Connection: close\r\n");
    let mut clients: Vec<TcpStream> = (0..300).map(|_| connect(port_of(&proxy))).collect();
    // In groups: the test's own server queues no more connections than the system allows.
    for group in clients.chunks_mut(32) {
        for client in group.iter_mut() {
            client.write_all(&request).unwrap();
        }
        for client in group {
            let (got, closed) = until_closed(client);
            assert!(closed && got.ends_with("\r\n\r\nok"), "{got:?}");
        }
    }
}

#[test]
fn a_connection_past_the_two_hundred_and_fifty_sixth_waits_for_one_to_end() {
    let server = answering();
    let proxy = open_proxy();
    let mut idle: Vec<TcpStream> = (0..256).map(|_| connect(port_of(&proxy))).collect();
    let mut waiting = connect(port_of(&proxy));
    waiting.write_all(&get(&proxy, server.port, "")).unwrap();
    let mut got = Vec::new();
    assert!(!read(&mut waiting, &mut got, Duration::from_millis(500)));
    assert!(got.is_empty());
    idle.pop();
    until(&mut waiting, "ok");
    let begun = Instant::now();
    proxy.close();
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
}

#[test]
fn a_client_that_does_not_read_stops_neither_others_nor_closing() {
    let large = server(Script {
        respond: Some(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n{}",
            "x".repeat(32 << 20),
            size = 32 << 20
        )),
        ..Script::default()
    });
    let small = answering();
    let proxy = open_proxy();
    let mut slow = connect(port_of(&proxy));
    slow.write_all(&get(&proxy, large.port, "")).unwrap();
    thread::sleep(Duration::from_millis(500));
    let mut other = connect(port_of(&proxy));
    other.write_all(&get(&proxy, small.port, "")).unwrap();
    until(&mut other, "ok");
    let begun = Instant::now();
    proxy.close();
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
}

/// Takes half a minute: the limit is the reference's.
#[test]
fn a_server_silent_for_thirty_seconds_is_given_up() {
    let silent = server(Script::default());
    let proxy = open_proxy();
    let mut client = connect(port_of(&proxy));
    client.write_all(&get(&proxy, silent.port, "")).unwrap();
    let mut tunnel = connect(port_of(&proxy));
    let request = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\n{}\r\n",
        silent.port,
        authorization(&proxy)
    );
    tunnel.write_all(request.as_bytes()).unwrap();
    until(&mut tunnel, "200 Connection Established\r\n\r\n");
    let begun = Instant::now();
    let mut got = Vec::new();
    assert!(read(&mut tunnel, &mut got, Duration::from_secs(40)));
    assert!(
        begun.elapsed() > Duration::from_secs(28),
        "{:?}",
        begun.elapsed()
    );
    let answer = until(&mut client, "Local browser server unavailable.");
    assert!(
        answer.starts_with("HTTP/1.1 502 Bad Gateway\r\n"),
        "{answer:?}"
    );
}
