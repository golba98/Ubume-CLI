//! What the engine's tests share: the recorded site, served as the browser's proxy.

#![allow(dead_code)] // Each test file uses a part of it.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use ubume_agent::browser::engine::{
    Browser, Context, ContextOptions, Failure, FailureKind, Launch, Limit, Page, PageEvent,
    ProxyAccess,
};
use ubume_core::{CancelToken, Host};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer, load_golden};

pub const WEBRTC: &str = "--force-webrtc-ip-handling-policy=disable_non_proxied_udp";
/// `user:pass`, as the proxy expects it.
const PROXY_LOGIN: &str = "Basic dXNlcjpwYXNz";

pub fn golden() -> Value {
    load_golden("agent", "browser_engine.json")
}

/// The golden's site behind a login, as the browser's proxy. `denied.test` is refused.
pub struct Site {
    pub server: LoopbackServer,
    seen: Arc<Mutex<Vec<String>>>,
}

fn answer(pages: &Value, request: &LoopbackRequest, again: bool) -> LoopbackResponse {
    let url = request.path.split('#').next().unwrap_or("");
    let Some(page) = pages.get(url) else {
        return LoopbackResponse::status(404).body("");
    };
    let late = if again {
        &page["delayAgain"]
    } else {
        &page["delay"]
    };
    if let Some(delay) = late.as_u64() {
        std::thread::sleep(Duration::from_millis(delay));
    }
    let status = page["status"].as_u64().unwrap_or(200) as u16;
    let headers = page["headers"].as_object();
    let mut response = LoopbackResponse::status(status).header("cache-control", "no-store");
    if headers.is_none_or(|headers| !headers.contains_key("content-type")) {
        response = response.header("content-type", "text/html; charset=utf-8");
    }
    for (name, value) in headers.into_iter().flatten() {
        response = response.header(name, value.as_str().unwrap_or(""));
    }
    if status == 204 {
        return response;
    }
    response.body(page["body"].as_str().unwrap_or(""))
}

impl Site {
    pub fn start(pages: Value) -> Site {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let server = LoopbackServer::start(move |request| {
            if request.method == "CONNECT" {
                return LoopbackResponse::status(403);
            }
            if request.header("proxy-authorization") != Some(PROXY_LOGIN) {
                return LoopbackResponse::status(407)
                    .header("proxy-authenticate", "Basic realm=\"proxy\"")
                    .body("");
            }
            let authorization = request
                .header("authorization")
                .map_or_else(String::new, |value| format!(" authorization={value}"));
            let line = format!("{} {}{authorization}", request.method, request.path);
            let again = {
                let mut log = log.lock().expect("the log");
                let again = log.contains(&line);
                log.push(line);
                again
            };
            if request.path.starts_with("http://denied.test/") {
                return LoopbackResponse::status(403);
            }
            answer(&pages, request, again)
        });
        Site { server, seen }
    }

    pub fn seen(&self) -> Vec<String> {
        let mut seen = self.seen.lock().expect("the log").clone();
        seen.sort();
        seen
    }

    pub fn clear(&self) {
        self.seen.lock().expect("the log").clear();
    }
}

/// Milliseconds for what has to work: on a busy computer Chromium was seen to take more than
/// eight seconds for the first answers of a new page.
pub const AMPLE: u64 = 60_000;

pub fn launch(chromium: &Path) -> Browser {
    let host = Host::current();
    let cancel = CancelToken::new();
    let args = [WEBRTC.to_string()];
    Browser::launch(
        &Launch {
            host: &host,
            executable: chromium.to_str().expect("a path in text"),
            headless: true,
            args: &args,
        },
        within(&cancel, AMPLE),
    )
    .unwrap_or_else(|failure| panic!("Chromium did not start: {failure}"))
}

pub fn within(cancel: &CancelToken, milliseconds: u64) -> Limit<'_> {
    Limit {
        deadline: Instant::now() + Duration::from_millis(milliseconds),
        cancel,
    }
}

pub type Events = Arc<Mutex<Vec<PageEvent>>>;

/// A context as the browser tool makes it: everything but `denied.test` is allowed.
pub fn context(browser: &Browser, proxy: &str, events: &Events) -> Context {
    let cancel = CancelToken::new();
    let log = events.clone();
    browser
        .new_context(
            ContextOptions {
                width: 1280,
                height: 720,
                proxy: ProxyAccess {
                    url: proxy.to_string(),
                    username: "user".to_string(),
                    password: "pass".to_string(),
                },
                allowed: Arc::new(|url| !url.starts_with("http://denied.test/")),
                events: Arc::new(move |event| log.lock().expect("the events").push(event)),
            },
            within(&cancel, AMPLE),
        )
        .unwrap_or_else(|failure| panic!("no context: {failure}"))
}

/// A context with one page.
pub fn page(browser: &Browser, site: &Site) -> (Context, Page) {
    let context = context(browser, site.server.url(), &Events::default());
    let cancel = CancelToken::new();
    let page = context
        .new_page(within(&cancel, AMPLE))
        .unwrap_or_else(|failure| panic!("no page: {failure}"));
    (context, page)
}

pub fn code(failure: &Failure) -> String {
    if failure.kind == FailureKind::Timeout {
        return "timeout".to_string();
    }
    let message = &failure.message;
    if let Some(at) = message.find("net::ERR_") {
        let end = message[at + 9..]
            .find(|c: char| !(c.is_ascii_uppercase() || c == '_'))
            .map_or(message.len(), |end| at + 9 + end);
        return message[at..end].to_string();
    }
    for known in ["Download is starting", "strict mode violation"] {
        if message.contains(known) {
            return known.to_string();
        }
    }
    "failed".to_string()
}

pub fn eval(page: &Page, expression: &str) -> Value {
    let cancel = CancelToken::new();
    page.main_frame()
        .evaluate(
            &format!("() => ({expression})"),
            json!(null),
            within(&cancel, AMPLE),
        )
        .unwrap_or_else(|failure| panic!("{expression}: {failure}"))
}

/// Waits for something that another thread or process brings about.
pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_millis(AMPLE),
            "no {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The processes whose command line holds `text`.
pub fn processes_with(text: &str) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(text))
        .map(str::to_string)
        .collect()
}
