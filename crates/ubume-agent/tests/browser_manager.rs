//! The browser manager beside the reference's backend: the same calls against the same
//! loopback site, with what the reference answered recorded by
//! `parity/agent/browser_manager.ts`. Then each rule by itself.

#![cfg(unix)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use ubume_agent::browser::manager::{Manager, SaveImage, link_address};
use ubume_agent::browser::worker::{Access, Backend};
use ubume_core::computer_use::types::{BrowserToolName, ComputerUseRequest, ImageAttachmentRef};
use ubume_core::provider_runtime::local_harness::runtime::transport::{Place, Places};
use ubume_core::provider_runtime::types::ImageMediaType;
use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, Report, load_golden};

fn golden() -> serde_json::Value {
    load_golden("agent", "browser_manager.json")
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Keeps a picture as the attachment store keeps one that needs no change.
fn store() -> SaveImage {
    Arc::new(|folder, data| {
        let id = hex(data);
        let bucket = PathBuf::from(folder).join("objects").join(&id[..2]);
        std::fs::create_dir_all(&bucket).map_err(|error| error.to_string())?;
        std::fs::write(bucket.join(&id), data).map_err(|error| error.to_string())?;
        let side = |at: usize| {
            data.get(at..at + 4)
                .and_then(|bytes| bytes.try_into().ok())
                .map(u32::from_be_bytes)
                .map(u64::from)
                .ok_or("not a PNG")
        };
        Ok(ImageAttachmentRef {
            attachment_id: format!("sha256:{id}"),
            media_type: ImageMediaType::Png,
            bytes: data.len() as u64,
            width: side(16)?,
            height: side(20)?,
            name: Some("browser-screenshot.png".to_string()),
            original_dimensions: None,
        })
    })
}

/// Carries bytes between a connection to `[::1]` and the site on 127.0.0.1, since `localhost`
/// may name either.
fn also_on_ipv6(port: u16) {
    let listener = TcpListener::bind(("::1", port)).expect("the same port on ::1");
    thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let Ok(far) = TcpStream::connect(("127.0.0.1", port)) else {
                continue;
            };
            for (from, to) in [(&near, &far), (&far, &near)] {
                let (Ok(mut from), Ok(mut to)) = (from.try_clone(), to.try_clone()) else {
                    continue;
                };
                thread::spawn(move || {
                    let mut buffer = [0u8; 8192];
                    while let Ok(count @ 1..) = from.read(&mut buffer) {
                        if to.write_all(&buffer[..count]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(Shutdown::Write);
                });
            }
        }
    });
}

struct Site {
    server: LoopbackServer,
    other: String,
}

impl Site {
    fn start() -> Site {
        let pages = golden()["site"].clone();
        let other = Arc::new(Mutex::new(String::new()));
        let named = Arc::clone(&other);
        let server = LoopbackServer::start(move |request| {
            let path = request.path.split('?').next().unwrap_or("");
            if path == "/slow" {
                thread::sleep(Duration::from_secs(3));
            }
            if let Some(body) = prefilled(path) {
                return LoopbackResponse::status(200)
                    .header("content-type", "text/html; charset=utf-8")
                    .body(body.replace("{other}", &named.lock().expect("the name")));
            }
            if path == "/to-forbidden" {
                return LoopbackResponse::status(302).header("location", FORBIDDEN);
            }
            let page = pages.get(path).or_else(|| {
                (path.starts_with("/secrets/") || path.starts_with("/second/"))
                    .then(|| &pages["/second"])
            });
            let Some(page) = page else {
                return LoopbackResponse::status(404)
                    .header("content-type", "text/html")
                    .body("<title>Missing</title>missing");
            };
            let status = page["status"].as_u64().unwrap_or(200) as u16;
            let mut response = LoopbackResponse::status(status).header("cache-control", "no-store");
            let headers = page["headers"].as_object();
            if headers.is_none_or(|headers| !headers.contains_key("content-type")) {
                response = response.header("content-type", "text/html; charset=utf-8");
            }
            for (name, value) in headers.into_iter().flatten() {
                response = response.header(name, value.as_str().unwrap_or(""));
            }
            if status == 204 {
                return response;
            }
            let body = page["body"].as_str().unwrap_or("");
            response.body(body.replace("{other}", &named.lock().expect("the name")))
        });
        let port = server.url().rsplit(':').next().expect("a port");
        let port: u16 = port.parse().expect("a number");
        also_on_ipv6(port);
        let name = format!("http://localhost:{port}");
        other.lock().expect("the name").clone_from(&name);
        Site {
            server,
            other: name,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.url())
    }
}

/// An address no rule but network access allows, to which no system has a route, so that
/// nothing leaves this machine: 203.0.113.1, for documentation, in the old IPv6 form. The
/// proxy answers for it either way.
const FORBIDDEN: &str = "http://[::cb00:7101]/";
const PROXY_DENIED: &str = "Browser network access denied.";
const PROXY_FAILED: &str = "Local browser server unavailable.";

/// The pages of the tests of the network rule, and the fields that hold `value` without
/// anyone having typed it: `/prefilled/<value>/<plain>` with the same fields in frames.
fn prefilled(path: &str) -> Option<String> {
    let mut parts = path.split('/').skip(1);
    let page = parts.next()?;
    let (value, plain) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let fields = format!(
        "<input type=password value={value}><input autocomplete=current-password value={value}>\
         <input autocomplete=cc-number value={value}><input autocomplete=cc-exp value={value}>\
         <input autocomplete=one-time-code value={value}><br><input name=Api_TOKEN value={value}>\
         <input data-ubume-sensitive=true value={value}><textarea name=token>{value}</textarea>\
         <input aria-label=Plain value={plain}>"
    );
    Some(match page {
        "prefilled" => format!(
            "<h2>Fields</h2>{fields}<br><iframe src=\"/prefilled-inner/{value}/{plain}\" width=900 height=120></iframe><br>\
             <iframe src=\"{{other}}/prefilled-inner/{value}/{plain}\" width=900 height=120></iframe>"
        ),
        "prefilled-inner" => fields,
        "framed-away" => "<p>Frame</p><iframe src=/to-forbidden width=600></iframe>".to_string(),
        "fooling" => "<p id=out></p><script>Element.prototype.matches = () => false; Element.prototype.setAttribute = () => {};</script>\
             <input type=password aria-label=Secret oninput=\"out.textContent = 'got ' + this.value\">"
            .to_string(),
        "fetcher" => format!(
            "<p id=out></p><button onclick=\"fetch('{FORBIDDEN}', {{ mode: 'no-cors' }}).then(\
             () => out.textContent = 'reached', () => out.textContent = 'refused')\">Fetch</button>\
             <button onclick=\"window.open('/to-forbidden')\">Popup</button>"
        ),
        _ => return None,
    })
}

/// A place of a call that no other is waiting before.
fn place() -> Place {
    Places::new().next()
}

/// The processes whose command line holds `text`.
fn processes_with(text: &str) -> Vec<String> {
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

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "no {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

type News = Arc<Mutex<Vec<(u32, bool)>>>;

/// A manager with a temporary folder of its own. Dropping it, also in a failed test, ends
/// its browsers and then asks that none of their processes is left.
struct Rig {
    manager: Manager,
    folder: tempfile::TempDir,
    started: News,
    calls: std::sync::atomic::AtomicU64,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.manager.shutdown();
        let folder = self.folder.path().to_string_lossy().into_owned();
        let started = Instant::now();
        while !processes_with(&folder).is_empty() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(20));
        }
        if !thread::panicking() {
            assert_eq!(
                processes_with(&folder),
                Vec::<String>::new(),
                "Chromium is left"
            );
        }
    }
}

fn capability(executable: &str, mode: &str, headed: bool) -> Value {
    json!({
        "kind": "browser", "mode": mode, "headedSupported": headed, "status": "available",
        "executablePath": executable, "reason": "",
    })
}

impl Rig {
    fn new(capability: &Value) -> Rig {
        Rig::with(capability, store())
    }

    fn with(capability: &Value, save: SaveImage) -> Rig {
        let folder = tempfile::tempdir().expect("a folder");
        let mut host = Host::current();
        host.env
            .set("TMPDIR", folder.path().to_string_lossy().as_ref());
        let started = News::default();
        let log = Arc::clone(&started);
        let manager = Manager::new(
            host,
            capability,
            Arc::new(move |pid, closed| log.lock().expect("the news").push((pid, closed))),
            save,
        );
        Rig {
            manager,
            folder,
            started,
            calls: 0.into(),
        }
    }

    /// Headless on the test Chromium; `None` without one.
    fn headless() -> Option<Rig> {
        let chromium = ubume_testkit::chromium()?;
        let chromium = chromium.to_str().expect("a path in text");
        Some(Rig::new(&capability(chromium, "headless", false)))
    }

    fn home(&self) -> String {
        self.folder
            .path()
            .join("home")
            .to_string_lossy()
            .into_owned()
    }

    fn call_with(&self, session: &str, tool: &str, args: Value, cancel: &CancelToken) -> Value {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let request = ComputerUseRequest {
            session_id: session.to_string(),
            call_id: call.to_string(),
            tool: BrowserToolName::from_id(tool).expect("a tool"),
            arguments: args.as_object().cloned().unwrap_or_default(),
        };
        let access = Access {
            network: false,
            dsh_home: self.home(),
        };
        self.manager.execute(&request, &access, cancel, place())
    }

    fn call(&self, tool: &str, args: Value) -> Value {
        self.call_with("s", tool, args, &CancelToken::new())
    }

    /// A call with network access.
    fn online(&self, tool: &str, args: Value) -> Value {
        let request = ComputerUseRequest {
            session_id: "s".to_string(),
            call_id: "online".to_string(),
            tool: BrowserToolName::from_id(tool).expect("a tool"),
            arguments: args.as_object().cloned().unwrap_or_default(),
        };
        let access = Access {
            network: true,
            dsh_home: self.home(),
        };
        let answer = self
            .manager
            .execute(&request, &access, &CancelToken::new(), place());
        assert_eq!(answer["ok"], json!(true), "{tool}: {}", text(&answer));
        answer["value"].clone()
    }

    /// The value of a call that must succeed.
    fn ok(&self, tool: &str, args: Value) -> Value {
        let answer = self.call(tool, args);
        assert_eq!(answer["ok"], json!(true), "{tool}: {}", text(&answer));
        answer["value"].clone()
    }
}

fn text(value: &Value) -> String {
    ubume_json::stringify(value)
}

fn code(answer: &Value) -> &str {
    answer["error"]["code"].as_str().unwrap_or("")
}

fn element(value: &Value, name: &str) -> String {
    value["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|element| element["name"] == json!(name))
        .and_then(|element| element["element"].as_str())
        .unwrap_or_else(|| panic!("no element {name}: {}", text(value)))
        .to_string()
}

#[test]
fn every_call_is_answered_as_the_reference_answers_it() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    let dead = {
        let spare = TcpListener::bind("127.0.0.1:0").expect("a port");
        format!("http://{}", spare.local_addr().expect("its address"))
    };
    let base = site.server.url().to_string();
    let host = base.trim_start_matches("http://").to_string();
    let home = rig.home();
    let mask = |text: &str| {
        text.replace(&base, "{site}")
            .replace(&site.other, "{other}")
            .replace(&dead, "{dead}")
            .replace(&host, "{host}")
            .replace(&home, "{home}")
    };
    let recorded = golden();
    let mut report = Report::default();
    let mut latest: HashMap<String, String> = HashMap::new();
    let mut older: HashMap<String, String> = HashMap::new();
    for (number, step) in recorded["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
    {
        let session = step["session"].as_str().unwrap_or("first");
        let given = if step["tool"].is_string() {
            &step["args"]
        } else {
            &step["approval"]
        };
        let given = ubume_json::parse(&given.to_string()).expect("arguments");
        let real = |value: &str| {
            let mut value = value
                .replace("{site}", &base)
                .replace("{other}", &site.other)
                .replace("{dead}", &dead);
            for (prefix, known) in [("{ref:", &latest), ("{old:", &older)] {
                if let Some(name) = value.strip_prefix(prefix).and_then(|v| v.strip_suffix('}')) {
                    value = known.get(name).map_or("e998", String::as_str).to_string();
                }
            }
            value
        };
        let args: Object = given
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| match value.as_str() {
                Some(value) => (key, Value::from(real(value))),
                None => (key, value),
            })
            .collect();
        let got = match step["tool"].as_str() {
            Some(tool) => {
                let mut answer = rig.call_with(
                    session,
                    tool,
                    Value::Object(args.clone()),
                    &CancelToken::new(),
                );
                if let Some(elements) = answer["value"]["elements"].as_array() {
                    older.extend(latest.drain());
                    for element in elements {
                        if let (Some(name), Some(id)) =
                            (element["name"].as_str(), element["element"].as_str())
                        {
                            latest.insert(name.to_string(), id.to_string());
                        }
                    }
                }
                if answer["value"]["image"].is_object() {
                    let path = answer["value"]["artifactPath"].as_str().expect("a path");
                    let kept = std::fs::read(path).expect("the picture is kept");
                    let id = format!("sha256:{}", hex(&kept));
                    assert_eq!(answer["value"]["image"]["attachmentId"], json!(id));
                    answer["value"]["image"]["attachmentId"] = json!("{id}");
                    answer["value"]["image"]["bytes"] = json!(0);
                    answer["value"]["artifactPath"] = json!("{path}");
                }
                answer
            }
            None => rig
                .manager
                .approval_state(
                    session,
                    &args,
                    step["typing"] == serde_json::Value::Bool(true),
                    &CancelToken::new(),
                    place(),
                )
                .unwrap_or_else(|_| json!({ "refused": true })),
        };
        let got: serde_json::Value =
            serde_json::from_str(&mask(&text(&got))).expect("an answer in JSON");
        report.check(
            || {
                format!(
                    "step {} {} {}",
                    number + 1,
                    step["tool"].as_str().unwrap_or("approval"),
                    step.get("args").unwrap_or(&step["approval"])
                )
            },
            got.to_string(),
            step["answer"].to_string(),
        );
    }
    report.finish("browser manager");
}

/// Where the shared address parser (the `url` crate) reads an address otherwise than Node:
/// a host that is an empty `xn--` label, and the empty folders of a `file:` address.
const READ_OTHERWISE: [(&str, &str, Option<&str>); 5] = [
    ("http://localhost/x", "https:xn--\\\\about:漢", None),
    (
        "chrome-error://chromewebdata/",
        "file:\\./\\\\./https:",
        Some("file:///https:"),
    ),
    (
        "chrome-error://chromewebdata/",
        "file:../\n\\\\",
        Some("file:///"),
    ),
    ("http://[::1]:5/p/q", "ws:xn--", None),
    ("chrome-error://chromewebdata/", "ws:xn--.", None),
];

#[test]
fn a_link_is_shown_as_the_reference_reads_it() {
    let mut report = Report::default();
    let mut otherwise = 0;
    for link in golden()["links"].as_array().expect("links") {
        let page = link[0].as_str().expect("a page");
        let href = link[1].as_str().expect("a link");
        let known = READ_OTHERWISE
            .iter()
            .find(|(on, of, _)| *on == page && *of == href);
        otherwise += usize::from(known.is_some());
        let want = match known {
            Some((_, _, ours)) => *ours,
            None => link[2].as_str(),
        };
        report.check(
            || format!("{href:?} on {page}"),
            link_address(page, href),
            want.map(str::to_string),
        );
    }
    assert!(otherwise >= READ_OTHERWISE.len());
    report.finish("links");
}

#[test]
fn what_is_typed_into_a_sensitive_field_never_comes_back() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/secrets") }));
    let typed = [
        ("Plain", "hunter-plain", json!(true)),
        ("Token", "hunter-token", json!(false)),
        ("Card", "4111111111111111", json!(false)),
        ("Once", "987654", json!(false)),
        ("New", "hunter-new", json!(false)),
    ];
    for (name, secret, sensitive) in &typed {
        // The page puts it into its title, address, text, a link and a label.
        let after = rig.ok(
            "browser_type",
            json!({ "role": "textbox", "name": name, "text": secret, "sensitive": sensitive }),
        );
        assert!(text(&after).contains("[redacted]"), "{name}");
    }
    let seen = rig.ok("browser_inspect", json!({}));
    let link = element(&seen, "link [redacted]");
    for (_, secret, _) in &typed {
        assert!(!text(&seen).contains(secret), "{secret}: {}", text(&seen));
    }
    let approval = rig
        .manager
        .approval_state(
            "s",
            json!({ "element": link }).as_object().expect("arguments"),
            false,
            &CancelToken::new(),
            place(),
        )
        .expect("an approval");
    for (_, secret, _) in &typed {
        assert!(!text(&approval).contains(secret), "{secret}");
    }
    // A closed browser forgets the secrets: the same text is shown again.
    rig.ok("browser_close", json!({}));
    let again = rig.ok(
        "browser_open",
        json!({ "url": site.url("/second/hunter-plain") }),
    );
    assert!(text(&again).contains("hunter-plain"));
}

#[test]
fn a_page_cannot_pass_a_password_field_off_as_another() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/fooling") }));
    let after = rig.ok(
        "browser_type",
        json!({ "selector": "input", "text": "hunter-two" }),
    );
    let seen = rig.ok("browser_inspect", json!({}));
    for answer in [&after, &seen] {
        assert!(!text(answer).contains("hunter-two"), "{}", text(answer));
    }
    assert!(text(&seen).contains("got [redacted]"), "{}", text(&seen));
}

/// The picture a screenshot call kept.
fn picture(rig: &Rig, args: Value) -> Vec<u8> {
    let taken = rig.ok("browser_screenshot", args);
    std::fs::read(taken["artifactPath"].as_str().expect("a path")).expect("the picture")
}

#[test]
fn sensitive_fields_are_covered_in_screenshots_in_every_frame() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    let fill = |name: &str, value: &str, sensitive: bool| {
        let seen = rig.ok("browser_inspect", json!({}));
        rig.ok(
            "browser_type",
            json!({ "element": element(&seen, name), "text": value, "sensitive": sensitive }),
        );
    };
    rig.ok("browser_open", json!({ "url": site.url("/frames") }));
    rig.ok("browser_wait", json!({ "loadState": "load" }));
    let pictures: Vec<Vec<u8>> = ["zq7", "zq7 and then a much longer one"]
        .iter()
        .map(|secret| {
            fill("Near password", secret, false);
            fill("Far password", secret, false);
            fill("Near field", secret, true);
            fill("Far field", "shown", false);
            // Without a caret or focus ring to tell the pictures apart.
            rig.ok("browser_click", json!({ "selector": "h2" }));
            picture(&rig, json!({}))
        })
        .collect();
    assert_eq!(pictures[0], pictures[1], "a covered value shows");
    // What is not sensitive does change the picture.
    fill("Far field", "something else", false);
    rig.ok("browser_click", json!({ "selector": "h2" }));
    assert_ne!(picture(&rig, json!({})), pictures[1]);
}

#[test]
fn fields_nobody_typed_into_are_covered_too() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    let shot = |value: &str, plain: &str| {
        rig.ok(
            "browser_open",
            json!({ "url": site.url(&format!("/prefilled/{value}/{plain}")) }),
        );
        rig.ok("browser_wait", json!({ "loadState": "networkidle" }));
        rig.ok("browser_wait", json!({ "delayMs": 500 }));
        picture(&rig, json!({}))
    };
    let first = shot("123", "same");
    let second = shot("987654321098", "same");
    assert_eq!(second, first, "a covered value shows");
    // What is not sensitive does change the picture.
    assert_ne!(shot("123", "other"), first);
}

#[test]
fn network_access_is_that_of_the_call_under_way() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/") }));
    let framed = json!({ "url": site.url("/framed-away") });
    let denied = rig.ok("browser_navigate", framed.clone());
    assert!(text(&denied).contains(PROXY_DENIED), "{}", text(&denied));
    // A redirect is judged by the proxy alone, which follows the call's access.
    let allowed = rig.online("browser_reload", json!({}));
    assert!(text(&allowed).contains(PROXY_FAILED), "{}", text(&allowed));
    let denied = rig.ok("browser_reload", json!({}));
    assert!(text(&denied).contains(PROXY_DENIED), "{}", text(&denied));

    // The page's own requests.
    let fetcher = rig.ok("browser_navigate", json!({ "url": site.url("/fetcher") }));
    let button = element(&fetcher, "Fetch");
    rig.online("browser_click", json!({ "element": button }));
    rig.online("browser_wait", json!({ "text": "reached" }));
    rig.ok("browser_reload", json!({}));
    rig.ok("browser_click", json!({ "text": "Fetch" }));
    rig.ok("browser_wait", json!({ "text": "refused" }));

    // A popup redirected there.
    // The click does not wait for it, so the refusal comes with it or with a later call.
    let mut answer = rig.call("browser_click", json!({ "text": "Popup" }));
    until("word of the refusal", || {
        assert!(!text(&answer).contains(PROXY_FAILED), "{}", text(&answer));
        if code(&answer) == "BROWSER_NETWORK_DENIED" {
            return true;
        }
        answer = rig.call("browser_wait", json!({ "delayMs": 10 }));
        false
    });
}

#[test]
fn an_address_reached_online_is_not_reached_again_offline() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/second") }));
    let there = rig.online("browser_navigate", json!({ "url": FORBIDDEN }));
    assert!(text(&there).contains(PROXY_FAILED), "{}", text(&there));
    // Nothing is loaded, but the page is still one that may not be read.
    for (tool, args) in [
        ("browser_wait", json!({ "delayMs": 10 })),
        ("browser_scroll", json!({ "direction": "down" })),
        ("browser_inspect", json!({})),
    ] {
        let answer = rig.call(tool, args);
        if tool != "browser_inspect" {
            assert_eq!(
                code(&answer),
                "BROWSER_NETWORK_DENIED",
                "{tool}: {}",
                text(&answer)
            );
        }
    }
    let answer = rig.call("browser_reload", json!({}));
    assert_eq!(code(&answer), "BROWSER_NETWORK_DENIED", "{}", text(&answer));
    rig.ok("browser_navigate", json!({ "url": site.url("/second") }));
    for tool in ["browser_back", "browser_forward"] {
        rig.online(tool, json!({}));
    }
    let answer = rig.call("browser_back", json!({}));
    assert_eq!(code(&answer), "BROWSER_NETWORK_DENIED", "{}", text(&answer));
    let ahead = rig.ok("browser_forward", json!({}));
    assert_eq!(ahead["page"]["title"], json!("Second"));
}

/// The processes of this browser that draw its pages.
fn renderers(browser: u32) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()
        .expect("ps runs");
    let listed = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut family = vec![browser.to_string()];
    let mut found = Vec::new();
    // Twice over, for a zygote between the two.
    for _ in 0..2 {
        for line in listed.lines() {
            let mut words = line.split_whitespace();
            let (Some(pid), Some(parent)) = (words.next(), words.next()) else {
                continue;
            };
            if family.iter().any(|one| one == parent) && !family.iter().any(|one| one == pid) {
                family.push(pid.to_string());
                if line.contains("--type=renderer") {
                    found.push(pid.to_string());
                }
            }
        }
    }
    found
}

#[test]
fn a_page_that_crashed_is_reported_as_closed() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/") }));
    let pid = rig.started.lock().expect("the news")[0].0;
    let drawing = renderers(pid);
    assert!(!drawing.is_empty());
    for renderer in &drawing {
        // One may have ended by itself meanwhile.
        let _ = std::process::Command::new("kill")
            .args(["-9", renderer])
            .status();
    }
    thread::sleep(Duration::from_millis(500));
    let answer = rig.call("browser_inspect", json!({}));
    assert_eq!(code(&answer), "BROWSER_CLOSED", "{}", text(&answer));
    rig.ok("browser_close", json!({}));
    rig.ok("browser_open", json!({ "url": site.url("/") }));
}

#[test]
fn a_picture_that_cannot_be_stored_gives_no_output() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let save: SaveImage = Arc::new(|_, _| Err("Image exceeds the configured byte limit.".into()));
    let rig = Rig::with(
        &capability(chromium.to_str().expect("a path"), "headless", false),
        save,
    );
    rig.ok("browser_open", json!({}));
    let answer = rig.call("browser_screenshot", json!({}));
    assert_eq!(code(&answer), "BROWSER_FAILED", "{}", text(&answer));
    assert!(answer.get("value").is_none());
}

#[test]
fn a_forbidden_address_starts_no_browser_and_is_never_reached() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    for url in [
        "http://example.invalid/",
        "http://10.0.0.1/",
        "https://127.0.0.1.example.invalid/",
    ] {
        let answer = rig.call("browser_open", json!({ "url": url }));
        assert_eq!(code(&answer), "BROWSER_NETWORK_DENIED", "{url}");
    }
    assert!(rig.started.lock().expect("the news").is_empty());

    // A redirect is not asked about by the engine, and the address the page ends on is
    // judged. Without a proxy the name would only fail to resolve; that the proxy refuses
    // it by the rule is `network_access_is_that_of_the_call_under_way`'s to show.
    rig.ok("browser_open", json!({ "url": site.url("/") }));
    let answer = rig.call(
        "browser_navigate",
        json!({ "url": site.url("/external-plain") }),
    );
    assert_eq!(code(&answer), "BROWSER_NETWORK_DENIED", "{}", text(&answer));

    // By script, and in a frame: stopped before the proxy, which would say it denied.
    rig.ok("browser_navigate", json!({ "url": site.url("/away") }));
    let answer = rig.call("browser_click", json!({ "text": "Script away" }));
    assert_eq!(code(&answer), "BROWSER_NETWORK_DENIED", "{}", text(&answer));
    rig.ok("browser_navigate", json!({ "url": site.url("/frames") }));
    let frames = rig.ok("browser_wait", json!({ "loadState": "load" }));
    assert!(
        text(&frames).contains("blocked by Chromium"),
        "{}",
        text(&frames)
    );
    assert!(!text(&frames).contains("Browser network access denied."));
}

#[test]
fn chromium_runs_sandboxed_with_webrtc_kept_on_the_proxy() {
    let Some(rig) = Rig::headless() else { return };
    rig.ok("browser_open", json!({}));
    let folder = rig.folder.path().to_string_lossy().into_owned();
    let command = processes_with(&folder)
        .into_iter()
        .find(|line| line.contains("--remote-debugging-pipe"))
        .expect("the browser process");
    assert!(command.contains("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
    assert!(!command.contains("--no-sandbox"), "{command}");
}

#[test]
fn a_cancelled_call_ends_at_once_and_the_browser_stays_usable() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    rig.ok("browser_open", json!({ "url": site.url("/") }));
    let done = CancelToken::new();
    done.cancel();
    let answer = rig.call_with("s", "browser_wait", json!({ "delayMs": 5000 }), &done);
    assert_eq!(code(&answer), "ABORTED");
    for (tool, args) in [
        ("browser_wait", json!({ "delayMs": 5000 })),
        ("browser_wait", json!({ "selector": "#never" })),
        ("browser_navigate", json!({ "url": site.url("/slow") })),
    ] {
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            stop.cancel();
        });
        let started = Instant::now();
        let answer = rig.call_with("s", tool, args, &cancel);
        later.join().expect("the cancelling thread");
        assert_eq!(code(&answer), "ABORTED", "{tool}: {}", text(&answer));
        assert!(started.elapsed() < Duration::from_millis(2500), "{tool}");
    }
    rig.ok("browser_navigate", json!({ "url": site.url("/second") }));
}

#[test]
fn closing_a_session_ends_its_call_and_its_browser_only() {
    let Some(rig) = Rig::headless() else { return };
    rig.ok("browser_open", json!({}));
    let kept = rig.call_with("kept", "browser_open", json!({}), &CancelToken::new());
    assert_eq!(kept["ok"], json!(true));
    let pid = rig.started.lock().expect("the news")[0].0;
    let answer = thread::scope(|scope| {
        let waiting = scope.spawn(|| rig.call("browser_wait", json!({ "delayMs": 5000 })));
        thread::sleep(Duration::from_millis(500));
        rig.manager.close_session("s", place());
        waiting.join().expect("the call")
    });
    assert_eq!(code(&answer), "ABORTED", "{}", text(&answer));
    until("closed process", || {
        rig.started.lock().expect("the news").contains(&(pid, true))
    });
    let answer = rig.call("browser_inspect", json!({}));
    assert_eq!(code(&answer), "BROWSER_CLOSED");
    let kept = rig.call_with("kept", "browser_inspect", json!({}), &CancelToken::new());
    assert_eq!(kept["ok"], json!(true), "{}", text(&kept));
}

#[test]
fn a_browser_that_died_is_reported_and_opening_starts_another() {
    let Some(rig) = Rig::headless() else { return };
    let site = Site::start();
    let opened = rig.ok("browser_open", json!({ "url": site.url("/") }));
    let pid = rig.started.lock().expect("the news")[0].0;
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    until("closed process", || {
        rig.started.lock().expect("the news").contains(&(pid, true))
    });
    let answer = rig.call(
        "browser_click",
        json!({ "element": element(&opened, "Click me") }),
    );
    assert_eq!(code(&answer), "BROWSER_CLOSED", "{}", text(&answer));
    let reopened = rig.ok("browser_open", json!({ "url": site.url("/") }));
    assert_ne!(element(&reopened, "Click me"), element(&opened, "Click me"));
    assert_eq!(rig.started.lock().expect("the news").len(), 3);
}

#[test]
fn a_browser_that_cannot_start_or_is_not_there_says_so() {
    let rig = Rig::new(&capability("/nonexistent/chromium", "headless", false));
    let answer = rig.call("browser_open", json!({}));
    assert_eq!(code(&answer), "BROWSER_LAUNCH_FAILED");
    assert!(text(&answer).contains("No sandbox bypass is attempted."));
    // `auto` with a desktop tries headed and then headless.
    let rig = Rig::new(&capability("/nonexistent/chromium", "auto", true));
    let answer = rig.call("browser_open", json!({}));
    assert!(
        text(&answer).contains("in headed or headless mode"),
        "{}",
        text(&answer)
    );
    let rig = Rig::new(
        &json!({ "status": "unavailable", "reason": "Run ubume browser install.", "mode": "auto" }),
    );
    let answer = rig.call("browser_open", json!({}));
    assert_eq!(code(&answer), "BROWSER_UNAVAILABLE");
    assert_eq!(
        answer["error"]["message"],
        json!("Run ubume browser install.")
    );
}

#[test]
fn auto_mode_falls_back_to_headless_and_says_so() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    // A browser that starts only headless, so that no window is ever opened.
    let folder = tempfile::tempdir().expect("a folder");
    let script = folder.path().join("headless-only");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" --headless \"*) exec \"{}\" \"$@\";; esac\nexit 1\n",
            chromium.display()
        ),
    )
    .expect("the script");
    ubume_testkit::make_executable(&script);
    let script = script.to_str().expect("a path");
    let rig = Rig::new(&capability(script, "auto", true));
    let asked = rig.call("browser_open", json!({ "mode": "headed" }));
    assert_eq!(code(&asked), "BROWSER_LAUNCH_FAILED", "{}", text(&asked));
    let opened = rig.ok("browser_open", json!({}));
    assert_eq!(
        opened["summary"],
        json!("Browser  Open (automatic headed launch unavailable; using headless)")
    );
    let conflict = rig.call("browser_open", json!({ "mode": "headed" }));
    assert_eq!(code(&conflict), "BROWSER_MODE_CONFLICT");
    rig.ok("browser_open", json!({ "mode": "auto" }));
}
