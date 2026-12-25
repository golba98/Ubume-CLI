//! What goes wrong: cancel, time limits, a crash, a killed browser, a proxy that refuses, and
//! that nothing of a browser stays behind.

#![cfg(unix)]

mod browser_engine_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use browser_engine_common::*;
use serde_json::{Value, json};
use ubume_agent::browser::engine::{
    Browser, Failure, FailureKind, Launch, LoadState, Locator, Page, PageEvent, Selector,
    launch_args,
};
use ubume_core::{CancelToken, Env, Host, Platform};
use ubume_testkit::{LoopbackResponse, LoopbackServer};

fn site() -> Site {
    Site::start(json!({
        "http://site.test/": { "body": "<title>Home</title><button>Go</button><input><select></select>" },
        "http://site.test/slow": { "body": "late", "delay": 3000 },
        "http://site.test/image": { "body": "<img src=/slow>" },
        "http://site.test/again": { "body": "again", "delayAgain": 3000 },
        "http://site.test/drawn": { "body": "<style>@keyframes turn { to { transform: rotate(360deg) } }
            div { animation: turn 1s linear infinite; width: 9px; height: 9px }</style>
            <div></div><input type=password><section style='width:9px;height:9px'></section>" },
        "http://site.test/file": { "body": "kept-nowhere-marker", "headers": {
            "content-type": "application/octet-stream",
            "content-disposition": "attachment; filename=kept.bin" } },
        "http://site.test/download": { "body": "<a href=/file>file</a><a download=kept2.bin href='data:text/plain,kept-nowhere-marker'>data</a>" },
        "http://site.test/socket": { "body": "<p></p><script>
            const out = document.querySelector('p');
            for (const host of ['site.test', location.hash.slice(1)]) {
                const socket = new WebSocket('ws://' + host + '/socket');
                socket.onerror = () => out.textContent += 'refused;';
                socket.onopen = () => out.textContent += 'open;';
            }
        </script>" },
    }))
}

fn css(page: &Page, selector: &str) -> Locator {
    page.main_frame()
        .locator(Selector::Css(selector.to_string()))
}

type Call = (
    &'static str,
    fn(&Page, ubume_agent::browser::engine::Limit<'_>) -> Result<(), Failure>,
);

/// One call of each kind that does not end by itself on the slow site's home page.
const ENDLESS: [Call; 15] = [
    ("goto", |page, limit| {
        page.goto("http://site.test/slow", limit)
    }),
    ("load", |page, limit| {
        page.wait_for_load_state(LoadState::Load, limit)
    }),
    ("click", |page, limit| css(page, "#absent").click(limit)),
    ("fill", |page, limit| css(page, "#absent").fill("x", limit)),
    ("press", |page, limit| {
        css(page, "#absent").press("a", limit)
    }),
    ("type", |page, limit| {
        css(page, "#absent").press_sequentially("x", limit)
    }),
    ("select", |page, limit| {
        css(page, "select").select_options(json!([{ "value": "none" }]), limit)
    }),
    ("visible", |page, limit| {
        css(page, "#absent").wait_visible(limit)
    }),
    ("text", |page, limit| {
        css(page, "#absent").inner_text(limit).map(drop)
    }),
    ("evaluate", |page, limit| {
        page.main_frame()
            .evaluate("() => new Promise(() => {})", Value::Null, limit)
            .map(drop)
    }),
    ("screenshot", |page, limit| {
        page.screenshot(Some(&css(page, "#absent")), &[], limit)
            .map(drop)
    }),
    ("reload", |page, limit| page.reload(limit)),
    ("back", |page, limit| page.go_back(limit)),
    ("snapshot", |page, limit| {
        css(page, "body").aria_snapshot(None, limit).map(drop)
    }),
    ("masked screenshot", |page, limit| {
        page.screenshot(None, &[css(page, "input")], limit)
            .map(drop)
    }),
];

/// The calls of [`ENDLESS`] that only stay open on a page prepared for them.
const PREPARED: [&str; 6] = [
    "goto",
    "load",
    "reload",
    "back",
    "snapshot",
    "masked screenshot",
];

/// Puts the page where `call` cannot end.
fn prepare(page: &Page, call: &str) {
    let cancel = CancelToken::new();
    let limit = within(&cancel, 10_000);
    let go = |url: &str| {
        page.goto(url, limit)
            .unwrap_or_else(|failure| panic!("{call}: {failure}"));
    };
    match call {
        "load" => go("http://site.test/image"),
        "reload" => go("http://site.test/again"),
        "back" => {
            go("http://site.test/again");
            go("http://site.test/");
        }
        _ => go("http://site.test/"),
    }
    // The renderer is busy for a while, so nothing can be read from the page.
    if matches!(call, "snapshot" | "masked screenshot") {
        eval(
            page,
            "void setTimeout(() => { const end = Date.now() + 2000; while (Date.now() < end); })",
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn every_kind_of_call_ends_at_its_time_limit_and_on_cancel() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    let browser = launch(&chromium);
    for (name, call) in ENDLESS {
        for cancelled in [false, true] {
            site.clear();
            let (context, page) = page(&browser, &site);
            prepare(&page, name);
            let cancel = CancelToken::new();
            let (limit, want) = if cancelled {
                (10_000, FailureKind::Cancelled)
            } else {
                (400, FailureKind::Timeout)
            };
            let other = cancel.clone();
            let cancelling = std::thread::spawn(move || {
                if cancelled {
                    std::thread::sleep(Duration::from_millis(300));
                    other.cancel();
                }
            });
            let started = Instant::now();
            let failure = call(&page, within(&cancel, limit)).expect_err(name);
            assert_eq!(failure.kind, want, "{name}: {failure}");
            assert!(
                started.elapsed() < Duration::from_millis(1500),
                "{name} took {:?}",
                started.elapsed()
            );
            cancelling.join().expect("the cancel thread");
            // The page is still usable.
            let cancel = CancelToken::new();
            page.goto("about:blank", within(&cancel, 10_000))
                .unwrap_or_else(|failure| panic!("after {name}: {failure}"));
            drop(context);
        }
    }
    browser.close();
}

#[test]
fn a_cancelled_call_sends_nothing() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    let browser = launch(&chromium);
    let (context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    cancel.cancel();
    let failure = page
        .goto("http://site.test/", within(&cancel, 10_000))
        .expect_err("cancelled");
    assert_eq!(failure.kind, FailureKind::Cancelled);
    let failure = context
        .new_page(within(&cancel, 10_000))
        .err()
        .expect("cancelled");
    assert_eq!(failure.kind, FailureKind::Cancelled);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(site.seen(), Vec::<String>::new());
    assert_eq!(context.pages().len(), 1);
    browser.close();
}

#[test]
fn a_crashed_page_ends_its_calls_and_leaves_the_others() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let folder = tempfile::tempdir().expect("a folder");
    let site = site();
    let browser = launch(&ubume_testkit::without_crash_dumps(
        &chromium,
        folder.path(),
    ));
    let events = Events::default();
    let context = context(&browser, site.server.url(), &events);
    let cancel = CancelToken::new();
    let limit = within(&cancel, 10_000);
    let crashing = context.new_page(limit).expect("a page");
    let other = context.new_page(limit).expect("a second page");
    crashing.goto("http://site.test/", limit).expect("home");
    let waiting = {
        let page = crashing.clone();
        std::thread::spawn(move || {
            let cancel = CancelToken::new();
            css(&page, "#absent").click(within(&cancel, 20_000))
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    // The navigation itself is given up as aborted before the renderer is seen to die.
    crashing.goto("chrome://crash", limit).expect_err("a crash");
    until("word of the crash", || {
        events
            .lock()
            .expect("the events")
            .iter()
            .any(|event| matches!(event, PageEvent::Crashed(page) if *page == crashing))
    });
    let failure = waiting.join().expect("the thread").expect_err("a crash");
    assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let failure = crashing.title(limit).expect_err("crashed");
    assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    other.goto("http://site.test/", limit).expect("still there");
    assert_eq!(other.title(limit).expect("a title"), "Home");
    browser.close();
}

#[test]
fn a_killed_browser_ends_every_call_at_once_and_leaves_nothing() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    let browser = launch(&chromium);
    let profile = browser.profile().to_path_buf();
    let name = profile
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    let told = Arc::new(AtomicUsize::new(0));
    let count = told.clone();
    browser.on_close(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let (_context, page) = page(&browser, &site);
    prepare(&page, "click");
    let waiting: Vec<_> = ENDLESS
        .into_iter()
        .filter(|(name, _)| !PREPARED.contains(name))
        .map(|(name, call)| {
            let page = page.clone();
            std::thread::spawn(move || {
                let cancel = CancelToken::new();
                (name, call(&page, within(&cancel, 30_000)))
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    assert!(processes_with(&name).len() > 1, "Chromium has helpers");
    let started = Instant::now();
    // The process this test started.
    let killed = std::process::Command::new("kill")
        .args(["-9", &browser.pid().to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    for thread in waiting {
        let (name, result) = thread.join().expect("the thread");
        let failure = result.expect_err(name);
        assert_eq!(failure.kind, FailureKind::Closed, "{name}: {failure}");
    }
    assert!(started.elapsed() < Duration::from_secs(3));
    until("word of the end", || told.load(Ordering::SeqCst) == 1);
    assert!(!browser.is_connected());
    let late = Arc::new(AtomicUsize::new(0));
    let count = late.clone();
    browser.on_close(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(late.load(Ordering::SeqCst), 1);
    drop(browser);
    until("end of the helpers", || processes_with(&name).is_empty());
    assert!(!profile.exists());
}

#[test]
fn closing_and_dropping_leave_no_process_and_no_profile() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    for dropped in [false, true] {
        let browser = launch(&chromium);
        let profile = browser.profile().to_path_buf();
        let name = profile
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        let (_context, page) = page(&browser, &site);
        prepare(&page, "click");
        assert!(profile.is_dir());
        assert!(processes_with(&name).len() > 1);
        if dropped {
            drop(browser);
        } else {
            browser.close();
            browser.close();
            assert!(!browser.is_connected());
        }
        until("end of the processes", || processes_with(&name).is_empty());
        assert!(!profile.exists(), "dropped: {dropped}");
        let cancel = CancelToken::new();
        let failure = page.title(within(&cancel, 10_000)).expect_err("gone");
        assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    }
}

#[test]
fn a_program_that_is_not_a_browser_is_an_error_and_leaves_no_profile() {
    let folder = tempfile::tempdir().expect("a folder");
    let root = folder.path().to_str().expect("text");
    let env = Env::from_pairs(Platform::Darwin, [("TMPDIR", root)]);
    let host = Host::new(Platform::Darwin, env, root, root);
    for executable in ["/usr/bin/false", "/nowhere/chromium"] {
        let cancel = CancelToken::new();
        let failure = Browser::launch(
            &Launch {
                host: &host,
                executable,
                headless: true,
                args: &[],
            },
            within(&cancel, 10_000),
        )
        .err()
        .expect(executable);
        assert_ne!(failure.kind, FailureKind::Timeout, "{failure}");
        assert_eq!(std::fs::read_dir(root).expect("the folder").count(), 0);
    }
}

/// A server that is reached only by a browser that goes around its proxy.
fn direct() -> LoopbackServer {
    LoopbackServer::start(|_| LoopbackResponse::text(200, "reached"))
}

#[test]
fn a_proxy_that_is_not_there_lets_nothing_through() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let direct = direct();
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("an address").port()
    };
    let browser = launch(&chromium);
    let context = context(
        &browser,
        &format!("http://127.0.0.1:{port}"),
        &Events::default(),
    );
    let cancel = CancelToken::new();
    let limit = within(&cancel, 10_000);
    let page = context.new_page(limit).expect("a page");
    for url in [direct.url().to_string(), "http://site.test/".to_string()] {
        let failure = page.goto(&url, limit).expect_err("no proxy");
        assert_eq!(
            code(&failure),
            "net::ERR_PROXY_CONNECTION_FAILED",
            "{failure}"
        );
    }
    assert!(direct.requests().is_empty());
    browser.close();
}

#[test]
fn a_proxy_that_refuses_the_login_is_asked_once() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let proxy = LoopbackServer::start(|_| {
        LoopbackResponse::status(407)
            .header("proxy-authenticate", "Basic realm=\"proxy\"")
            .body("")
    });
    let browser = launch(&chromium);
    let context = context(&browser, proxy.url(), &Events::default());
    let cancel = CancelToken::new();
    let limit = within(&cancel, 10_000);
    let page = context.new_page(limit).expect("a page");
    let result = page.goto("http://site.test/", limit);
    assert!(result.is_err() || eval(&page, "document.body.innerText") == json!(""));
    // Chromium also tries to reach servers of its own, which the proxy gets to refuse too.
    let logins: Vec<bool> = proxy
        .requests()
        .iter()
        .filter(|request| request.path == "http://site.test/")
        .map(|request| request.header("proxy-authorization").is_some())
        .collect();
    assert_eq!(logins, [false, true]);
    browser.close();
}

#[test]
fn web_sockets_only_reach_the_proxy() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let direct = direct();
    let site = site();
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    let limit = within(&cancel, 10_000);
    let host = direct.url().trim_start_matches("http://");
    page.goto(&format!("http://site.test/socket#{host}"), limit)
        .expect("the page");
    until("two refusals", || {
        eval(&page, "document.querySelector('p').textContent") == json!("refused;refused;")
    });
    assert!(direct.requests().is_empty());
    browser.close();
}

/// A host whose temporary and home folder is `folder`.
fn host_in(folder: &std::path::Path) -> Host {
    let root = folder.to_str().expect("text");
    let env = Env::from_pairs(Platform::Darwin, [("TMPDIR", root), ("HOME", root)]);
    Host::new(Platform::Darwin, env, root, root)
}

fn launch_in(
    folder: &std::path::Path,
    executable: &std::path::Path,
    headless: bool,
    cancel: &CancelToken,
    milliseconds: u64,
) -> Result<Browser, Failure> {
    let host = host_in(folder);
    Browser::launch(
        &Launch {
            host: &host,
            executable: executable.to_str().expect("text"),
            headless,
            args: &[WEBRTC.to_string()],
        },
        within(cancel, milliseconds),
    )
}

fn script(folder: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("written");
    ubume_testkit::make_executable(&path);
    path
}

fn command_line(pid: &str) -> String {
    let output = std::process::Command::new("ps")
        .args(["-ww", "-o", "command=", "-p", pid])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn assert_switches(line: &str, headless: bool, profile_root: &str) {
    let start = line.find(" --").expect("switches");
    let expected = launch_args(headless, &[WEBRTC.to_string()], "PROFILE").join(" ");
    let got = &line[start + 1..];
    let profile = got
        .split("--user-data-dir=")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .expect("a profile");
    assert!(profile.starts_with(profile_root), "{profile}");
    assert_eq!(got.replace(profile, "PROFILE"), expected);
    assert!(!line.contains("--no-sandbox") && !line.contains("--disable-setuid-sandbox"));
}

#[test]
fn the_started_process_has_exactly_these_switches() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let folder = tempfile::tempdir().expect("a folder");
    let root = folder.path().to_str().expect("text");
    let cancel = CancelToken::new();
    let browser = launch_in(folder.path(), &chromium, true, &cancel, 30_000).expect("starts");
    assert_switches(&command_line(&browser.pid().to_string()), true, root);
    browser.close();
    // Headed, a program that only records stands in, so that no window opens. Its launch is
    // cancelled while it is under way, which ends it and removes the profile quickly.
    let fake = script(folder.path(), "recorder", "sleep 30");
    let cancel = CancelToken::new();
    std::thread::scope(|scope| {
        let launching =
            scope.spawn(|| launch_in(folder.path(), &fake, false, &cancel, 30_000).err());
        let name = fake.to_str().expect("text");
        let mut found = Vec::new();
        until("the process", || {
            found = processes_with(name);
            !found.is_empty()
        });
        let pid = found[0].split_whitespace().next().expect("a number");
        assert_switches(&command_line(pid), false, root);
        let started = Instant::now();
        cancel.cancel();
        let failure = launching.join().expect("the thread").expect("cancelled");
        assert_eq!(failure.kind, FailureKind::Cancelled, "{failure}");
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(processes_with(name).is_empty());
    });
    let left: Vec<_> = std::fs::read_dir(folder.path())
        .expect("the folder")
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("ubume-browser-profile-")
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_process_that_got_away_with_the_pipes_does_not_hold_up_the_end() {
    let folder = tempfile::tempdir().expect("a folder");
    let number = folder.path().join("escaped");
    // The number appears under its name only once it is complete and the process is away.
    let fake = script(
        folder.path(),
        "escaping",
        &format!(
            "/usr/bin/perl -MPOSIX -e 'if (fork() == 0) {{ setsid(); open F, \">\", \"{number}.part\"; print F $$; close F; rename \"{number}.part\", \"{number}\"; sleep 20 }} else {{ sleep 30 }}'",
            number = number.display()
        ),
    );
    let cancel = CancelToken::new();
    let (failure, took) = std::thread::scope(|scope| {
        let launching =
            scope.spawn(|| launch_in(folder.path(), &fake, true, &cancel, 30_000).err());
        until("the process that got away", || number.exists());
        let started = Instant::now();
        cancel.cancel();
        let failure = launching
            .join()
            .expect("the thread")
            .expect("never answers");
        (failure, started.elapsed())
    });
    let escaped = std::fs::read_to_string(&number).expect("the number of the one that got away");
    // It is this test's own: end it.
    let ended = std::process::Command::new("kill")
        .args(["-9", escaped.trim()])
        .status()
        .expect("kill runs");
    assert!(ended.success(), "it was still there");
    assert_eq!(failure.kind, FailureKind::Cancelled, "{failure}");
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn closing_while_calls_run_is_quick_and_ends_them() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    prepare(&page, "click");
    let waiting: Vec<_> = ENDLESS
        .into_iter()
        .filter(|(name, _)| !PREPARED.contains(name))
        .map(|(name, call)| {
            let page = page.clone();
            std::thread::spawn(move || {
                let cancel = CancelToken::new();
                (name, call(&page, within(&cancel, 30_000)))
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    browser.close();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    for thread in waiting {
        let (name, result) = thread.join().expect("the thread");
        let failure = result.expect_err(name);
        assert_eq!(failure.kind, FailureKind::Closed, "{name}: {failure}");
    }
}

fn holds(folder: &std::path::Path, marker: &[u8], found: &mut Vec<String>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            holds(&path, marker, found);
        } else if path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name.starts_with("kept") || name.ends_with(".crdownload")
        }) || std::fs::read(&path)
            .is_ok_and(|bytes| bytes.windows(marker.len()).any(|part| part == marker))
        {
            found.push(path.display().to_string());
        }
    }
}

#[test]
fn a_download_leaves_no_file_anywhere() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let folder = tempfile::tempdir().expect("a folder");
    let site = site();
    let cancel = CancelToken::new();
    let browser = launch_in(folder.path(), &chromium, true, &cancel, 30_000).expect("starts");
    let (_context, page) = page(&browser, &site);
    let limit = within(&cancel, 10_000);
    let failure = page
        .goto("http://site.test/file", limit)
        .expect_err("a download");
    assert_eq!(code(&failure), "Download is starting");
    page.goto("http://site.test/download", limit)
        .expect("opens");
    for link in ["a[href='/file']", "a[download]"] {
        css(&page, link).click(limit).expect("clicked");
    }
    std::thread::sleep(Duration::from_millis(700));
    let mut found = Vec::new();
    holds(folder.path(), b"kept-nowhere-marker", &mut found);
    // The page that links to the data holds the words; no file of the download does.
    found.retain(|path| !path.contains("/Cache"));
    assert_eq!(found, Vec::<String>::new());
    browser.close();
}

#[test]
fn a_screenshot_that_fails_or_is_cancelled_leaves_the_page_unmasked() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = site();
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    page.goto("http://site.test/drawn", within(&cancel, 10_000))
        .expect("opens");
    let untouched = || {
        assert_eq!(
            eval(
                &page,
                "[document.querySelector('x-pw-glass') === null, document.getAnimations().length, document.querySelector('input').style.caretColor]"
            ),
            json!([true, 1, ""])
        );
    };
    let mask = [css(&page, "input")];
    let mut ended = [0, 0];
    for delay in 0..40 {
        for cancelled in [true, false] {
            let cancel = CancelToken::new();
            let other = cancel.clone();
            let limit = if cancelled { 10_000 } else { delay * 2 };
            let cancelling = std::thread::spawn(move || {
                if cancelled {
                    std::thread::sleep(Duration::from_millis(delay * 2));
                    other.cancel();
                }
            });
            match page.screenshot(None, &mask, within(&cancel, limit)) {
                Ok(_) => {}
                Err(_) => ended[usize::from(cancelled)] += 1,
            }
            cancelling.join().expect("the cancel thread");
            untouched();
        }
    }
    assert!(ended[0] > 0 && ended[1] > 0, "{ended:?}");
    // A mask that cannot be applied, after the page was frozen.
    let broken = [css(&page, "input"), css(&page, "input:nth-of-type(")];
    let failure = page
        .screenshot(None, &broken, within(&cancel, 5_000))
        .expect_err("not a selector");
    assert_eq!(failure.kind, FailureKind::Failed, "{failure}");
    untouched();
    browser.close();
}
