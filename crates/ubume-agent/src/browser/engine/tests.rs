//! What can only be seen inside the engine, in the Chromium of `UBUME_TEST_CHROMIUM`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::{CancelToken, Host};
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, load_golden};

use super::*;

/// For what has to work: a busy computer can take seconds for a new page.
const AMPLE: Duration = Duration::from_secs(60);

/// A proxy that serves a few made-up sites itself and asks for a login.
fn sites() -> LoopbackServer {
    LoopbackServer::start(|request| {
        if request.header("proxy-authorization").is_none() {
            return LoopbackResponse::status(407)
                .header("proxy-authenticate", "Basic realm=\"proxy\"")
                .body("");
        }
        let page = |body: &str| {
            LoopbackResponse::status(200)
                .header("content-type", "text/html")
                .header("cache-control", "no-store")
                .body(body)
        };
        match request.path.as_str() {
            "http://site.test/hop" => LoopbackResponse::status(302)
                .header("location", "/")
                .body(""),
            "http://site.test/frames" => page("<iframe src=\"http://other.test/\"></iframe>"),
            "http://site.test/secret" => page(
                "<iframe src=\"http://other.test/card\" style=\"width:300px;height:100px\"></iframe>",
            ),
            "http://other.test/card" => page("<input type=password value=1234>"),
            _ => page("<img src=\"/picture\">page"),
        }
    })
}

struct Run {
    _folder: tempfile::TempDir,
    browser: Browser,
    context: Context,
    events: Arc<Mutex<Vec<PageEvent>>>,
    cancel: CancelToken,
    sites: LoopbackServer,
}

impl Run {
    fn start() -> Option<Run> {
        let folder = tempfile::tempdir().expect("a folder");
        let chromium = ubume_testkit::chromium()?;
        let chromium = ubume_testkit::without_crash_dumps(&chromium, folder.path());
        let sites = sites();
        let cancel = CancelToken::new();
        let limit = Limit {
            deadline: Instant::now() + Duration::from_secs(30),
            cancel: &cancel,
        };
        let host = Host::current();
        let browser = Browser::launch(
            &Launch {
                host: &host,
                executable: chromium.to_str().expect("a path in text"),
                headless: true,
                args: &[],
            },
            limit,
        )
        .expect("Chromium starts");
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        let context = browser
            .new_context(
                ContextOptions {
                    width: 800,
                    height: 600,
                    proxy: ProxyAccess {
                        url: sites.url().to_string(),
                        username: "user".to_string(),
                        password: "pass".to_string(),
                    },
                    allowed: Arc::new(|_| true),
                    events: Arc::new(move |event| log.lock().expect("the events").push(event)),
                },
                limit,
            )
            .expect("a context");
        Some(Run {
            _folder: folder,
            browser,
            context,
            events,
            cancel,
            sites,
        })
    }

    fn limit(&self) -> Limit<'_> {
        Limit {
            deadline: Instant::now() + AMPLE,
            cancel: &self.cancel,
        }
    }

    fn page(&self, url: &str) -> Page {
        let page = self.context.new_page(self.limit()).expect("a page");
        page.goto(url, self.limit()).expect("opens");
        page.wait_for_load_state(LoadState::Load, self.limit())
            .expect("loads");
        page
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < AMPLE, "no {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_crashed_frame_of_another_site_crashes_the_page() {
    let Some(run) = Run::start() else {
        return;
    };
    let golden: Value = load_golden("agent", "browser_engine.json");
    assert_eq!(golden["frameCrashCrashesThePage"], json!(true));
    let page = run.page("http://site.test/frames");
    let frame = page.frames()[1].clone();
    let session = {
        let state = page.connection.lock();
        state.pages[&page.target].frames[&frame.id]
            .session
            .clone()
            .expect("the frame runs in a process of its own")
    };
    page.connection
        .lock()
        .tell(&session, "Page.crash", json!({}));
    until("word of the crash", || {
        run.events
            .lock()
            .expect("the events")
            .iter()
            .any(|event| matches!(event, PageEvent::Crashed(crashed) if *crashed == page))
    });
    let failure = page.title(run.limit()).expect_err("crashed");
    assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    run.browser.close();
}

#[test]
fn nothing_is_kept_of_a_request_that_ended() {
    let Some(run) = Run::start() else {
        return;
    };
    let page = run.page("http://site.test/hop");
    page.goto("http://site.test/frames", run.limit())
        .expect("opens");
    page.wait_for_load_state(LoadState::NetworkIdle, run.limit())
        .expect("idle");
    until("the last request's end", || {
        let state = page.connection.lock();
        state.allowed.is_empty() && state.logged_in.is_empty()
    });
    run.browser.close();
}

#[test]
fn a_frame_that_came_back_to_its_parents_process_is_no_longer_marked_as_moved() {
    let Some(run) = Run::start() else {
        return;
    };
    let page = run.page("http://site.test/frames");
    let frame = page.frames()[1].clone();
    let apart = || {
        let state = page.connection.lock();
        let found = &state.pages[&page.target].frames[&frame.id];
        (found.session.is_some(), found.swapped)
    };
    assert_eq!(apart(), (true, false));
    page.main_frame()
        .evaluate(
            "() => { document.querySelector('iframe').src = 'http://site.test/'; }",
            Value::Null,
            run.limit(),
        )
        .expect("moved");
    until("the frame's return", || apart() == (false, false));
    run.browser.close();
}

/// A frame that never draws cannot be told from one whose masks are not painted yet.
#[test]
fn a_shown_frame_that_does_not_draw_its_masks_is_not_pictured() {
    let Some(run) = Run::start() else {
        return;
    };
    let page = run.page("http://site.test/secret");
    let frame = page.frames()[1].clone();
    let mask = [frame.locator(Selector::Css("input".to_string()))];
    page.screenshot(None, &mask, run.limit()).expect("drawn");
    let (session, context) = frame.utility(run.limit()).ok().expect("a world");
    page.connection
        .call(
            &session,
            "Runtime.evaluate",
            json!({ "expression": "window.requestAnimationFrame = () => 0", "contextId": context }),
            run.limit(),
        )
        .expect("replaced");
    let started = Instant::now();
    let failure = page
        .screenshot(None, &mask, run.limit())
        .expect_err("not drawn");
    assert_eq!(failure.kind, FailureKind::Failed, "{failure}");
    assert!(failure.message.contains("masked frame"), "{failure}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let style = |style: &str| {
        page.main_frame()
            .evaluate(
                "(style) => { document.querySelector('iframe').style.cssText = style; }",
                json!(style),
                run.limit(),
            )
            .expect("styled");
    };
    // Without a box, or outside the picture, none of it can show.
    for hidden in [
        "display:none",
        "width:0;height:0;border:0",
        "position:absolute;top:5000px",
    ] {
        style(hidden);
        page.screenshot(None, &mask, run.limit())
            .unwrap_or_else(|failure| panic!("{hidden}: {failure}"));
    }
    run.browser.close();
}

#[test]
fn a_time_that_is_up_during_a_try_still_says_what_was_in_the_way() {
    let Some(run) = Run::start() else { return };
    let page = run.page("http://site.test/");
    let limit = Limit {
        deadline: Instant::now() + Duration::from_secs(10),
        cancel: &run.cancel,
    };
    let picture = page.main_frame().locator(Selector::Css("img".to_string()));
    let failure = picture
        .with(limit, true, |element| {
            let mut tries = 0;
            let done = actions::on_element(element, true, limit, |_| {
                tries += 1;
                if tries == 1 {
                    return Ok(actions::Try::Not("<div/> intercepts pointer events".into()));
                }
                let late = Failure::new(FailureKind::Timeout, "Timeout exceeded");
                Err(locator::Fault::Fatal(late))
            });
            Ok(done.map_err(locator::Fault::Fatal)?.then_some(()))
        })
        .expect_err("the time is up");
    assert_eq!(failure.kind, FailureKind::Timeout);
    assert_eq!(
        failure.message,
        "Timeout exceeded: <div/> intercepts pointer events"
    );
    run.browser.close();
}

/// Clicks a button whose handler for `event` never comes back; meanwhile Chromium is told to
/// do `end` with the page's target.
fn click_that_never_comes_back(run: &Run, event: &str, end: &str) -> Result<(), Failure> {
    let page = run.page("http://site.test/");
    page.main_frame()
        .evaluate(
            "(event) => {
                document.body.innerHTML = '<button>go</button>';
                document.querySelector('button').addEventListener(event, () => {
                    const request = new XMLHttpRequest();
                    request.open('GET', '/in-' + event, false);
                    request.send();
                    for (;;);
                });
            }",
            json!(event),
            run.limit(),
        )
        .expect("a button");
    let inside = format!("http://site.test/in-{event}");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            until("event in the page", || {
                run.sites.requests().iter().any(|seen| seen.path == inside)
            });
            let which = json!({ "targetId": page.target });
            page.connection.lock().tell("", end, which);
        });
        let button = page
            .main_frame()
            .locator(Selector::Css("button".to_string()));
        let clicked = button.click(run.limit());
        until("end of the page", || page.is_closed());
        clicked
    })
}

#[test]
fn a_click_whose_window_goes_before_it_is_answered_is_done() {
    let Some(run) = Run::start() else { return };
    // The events that Chromium has answered by then: two at most, one at most, none.
    for event in ["click", "mousedown", "mousemove"] {
        click_that_never_comes_back(&run, event, "Target.closeTarget")
            .unwrap_or_else(|failure| panic!("{event}: {failure}"));
    }
    run.browser.close();
}

#[test]
fn a_click_fails_when_the_browser_dies_or_the_page_was_gone() {
    let Some(run) = Run::start() else { return };
    let page = run.page("http://site.test/");
    let picture = page.main_frame().locator(Selector::Css("img".to_string()));
    let which = json!({ "targetId": page.target });
    page.connection.lock().tell("", "Target.closeTarget", which);
    until("end of the page", || page.is_closed());
    let failure = picture.click(run.limit()).expect_err("no page");
    assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    let failure =
        click_that_never_comes_back(&run, "click", "Browser.crash").expect_err("no browser");
    assert_eq!(failure.kind, FailureKind::Closed, "{failure}");
    run.browser.close();
}
