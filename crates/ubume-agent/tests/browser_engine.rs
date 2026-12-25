//! The engine beside Playwright: the same steps on the same site, with what Playwright did
//! recorded by `parity/agent/browser_engine.ts`.

#![cfg(unix)]

mod browser_engine_common;

use base64::Engine;
use browser_engine_common::*;
use serde_json::{Value, json};
use ubume_agent::browser::engine::{
    Context, Failure, Frame, LoadState, Locator, Page, Selector, launch_args,
};
use ubume_core::CancelToken;
use ubume_testkit::Report;

fn find(frame: &Frame, target: &Value) -> Locator {
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    frame.locator(if let Some(role) = target["role"].as_str() {
        Selector::Role {
            role: role.to_string(),
            name: text(&target["name"]),
        }
    } else if let Some(wanted) = target["text"].as_str() {
        Selector::Text(wanted.to_string())
    } else {
        Selector::Css(text(&target["css"]))
    })
}

/// Carries out a step. `runs_out` says that the reference ran out of time there.
fn run(context: &Context, page: &Page, step: &[Value], runs_out: bool) -> Result<Value, Failure> {
    let cancel = CancelToken::new();
    let op = step[0].as_str().expect("an operation");
    let first = step.get(1).cloned().unwrap_or(Value::Null);
    let second = step.get(2).cloned().unwrap_or(Value::Null);
    let third = step.get(3).cloned().unwrap_or(Value::Null);
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let usual = if runs_out { 10_000 } else { AMPLE };
    let limit = |given: &Value| within(&cancel, given.as_u64().unwrap_or(usual));
    let main = page.main_frame();
    let css = |selector: &Value| main.locator(Selector::Css(text(selector)));
    Ok(match op {
        "shot" => {
            let target = (!first.is_null()).then(|| find(&main, &first));
            let mask: Vec<Locator> = second
                .as_array()
                .expect("masks")
                .iter()
                .map(|mask| {
                    let frame = mask[1]
                        .as_u64()
                        .map(|at| page.frames()[at as usize].clone());
                    find(frame.as_ref().unwrap_or(&main), &mask[0])
                })
                .collect();
            let picture = page.screenshot(target.as_ref(), &mask, limit(&Value::Null))?;
            pixels(page, &picture, &third)
        }
        "sleep" => {
            std::thread::sleep(std::time::Duration::from_millis(
                first.as_u64().expect("milliseconds"),
            ));
            Value::Null
        }
        "shotmain" | "shotall" => {
            let password = Selector::Css("input[type=\"password\"]".to_string());
            let mask: Vec<Locator> = page
                .frames()
                .iter()
                .take(if op == "shotmain" { 1 } else { usize::MAX })
                .map(|frame| frame.locator(password.clone()))
                .collect();
            let picture = page.screenshot(None, &mask, limit(&json!(5000)))?;
            pixels(page, &picture, &first)
        }
        "goto" => page
            .goto(&text(&first), limit(&second))
            .map(|()| Value::Null)?,
        "back" => page.go_back(limit(&first)).map(|()| Value::Null)?,
        "forward" => page.go_forward(limit(&first)).map(|()| Value::Null)?,
        "reload" => page.reload(limit(&first)).map(|()| Value::Null)?,
        "load" => {
            let state = match text(&first).as_str() {
                "load" => LoadState::Load,
                "networkidle" => LoadState::NetworkIdle,
                _ => LoadState::DomContentLoaded,
            };
            page.wait_for_load_state(state, limit(&second))?;
            Value::Null
        }
        "url" => json!(page.url()),
        "title" => json!(page.title(limit(&first))?),
        "click" => find(&main, &first)
            .click(limit(&second))
            .map(|()| Value::Null)?,
        "count" => json!(find(&main, &first).count(limit(&second))?),
        "text" => json!(find(&main, &first).inner_text(limit(&second))?),
        "attribute" => json!(find(&main, &first).attribute(&text(&second), limit(&third))?),
        "visible" => find(&main, &first)
            .wait_visible(limit(&second))
            .map(|()| Value::Null)?,
        "fill" => find(&main, &first)
            .fill(&text(&second), limit(&third))
            .map(|()| Value::Null)?,
        "type" => find(&main, &first)
            .press_sequentially(&text(&second), limit(&third))
            .map(|()| Value::Null)?,
        "press" => find(&main, &first)
            .press(&text(&second), limit(&third))
            .map(|()| Value::Null)?,
        "pagepress" => page
            .press(&text(&first), limit(&second))
            .map(|()| Value::Null)?,
        "focus" => css(&first).evaluate(
            "(el) => { el.focus(); el.value = ''; }",
            Value::Null,
            limit(&second),
        )?,
        "value" => css(&first).evaluate("(el) => el.value", Value::Null, limit(&second))?,
        "select" => find(&main, &first)
            .select_options(second.clone(), limit(&third))
            .map(|()| Value::Null)?,
        "eval" => eval(page, &text(&first)),
        "wait" => {
            let expression = format!("() => ({})", text(&first));
            for _ in 0..500 {
                let done =
                    page.main_frame()
                        .evaluate(&expression, Value::Null, limit(&Value::Null));
                if done.is_ok_and(|done| done == json!(true)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Value::Null
        }
        "snapshot" => css(&first["css"]).aria_snapshot(
            second.as_u64().map(|depth| depth as u32),
            limit(&Value::Null),
        )?,
        "frameclick" => {
            let frame = page.frames()[first.as_u64().expect("a frame") as usize].clone();
            find(&frame, &second).click(limit(&third))?;
            json!(
                find(&frame, &json!({ "css": "button, a" }))
                    .nth(0)
                    .inner_text(limit(&Value::Null))?
            )
        }
        "framefill" => {
            let frame = page.frames()[first.as_u64().expect("a frame") as usize].clone();
            find(&frame, &second).fill(&text(&third), limit(&Value::Null))?;
            find(&frame, &second).evaluate("(el) => el.value", Value::Null, limit(&Value::Null))?
        }
        "frameurls" => json!(
            page.frames()
                .iter()
                .map(|frame| frame.evaluate(
                    "() => location.href",
                    Value::Null,
                    limit(&Value::Null)
                ))
                .collect::<Result<Vec<_>, _>>()?
        ),
        "closerclick" | "closerpress" => {
            let popup = context.pages()[1].clone();
            popup.wait_for_load_state(LoadState::Load, limit(&Value::Null))?;
            let button = find(&popup.main_frame(), &first);
            if op == "closerclick" {
                button.click(limit(&second))?;
            } else {
                button.press(&text(&second), limit(&Value::Null))?;
            }
            until("the popup's end", || popup.is_closed());
            json!(context.pages().len())
        }
        "pages" => {
            let wanted = first.as_u64().expect("a number") as usize;
            until("further page", || context.pages().len() >= wanted);
            std::thread::sleep(std::time::Duration::from_millis(300));
            json!(
                context
                    .pages()
                    .iter()
                    .map(|other| json!([other.url(), eval(other, "[innerWidth, innerHeight]")]))
                    .collect::<Vec<_>>()
            )
        }
        other => panic!("unknown step {other}"),
    })
}

/// The picture's size and the colours at these points, read back in the page.
fn pixels(page: &Page, picture: &[u8], points: &Value) -> Value {
    let cancel = CancelToken::new();
    let data = base64::engine::general_purpose::STANDARD.encode(picture);
    page.main_frame()
        .evaluate(
            "async ({ data, points }) => {
                const image = new Image();
                image.src = 'data:image/png;base64,' + data;
                await image.decode();
                const canvas = document.createElement('canvas');
                canvas.width = image.width;
                canvas.height = image.height;
                const paint = canvas.getContext('2d');
                paint.drawImage(image, 0, 0);
                return { size: [image.width, image.height], pixels: points.map(([x, y]) => [...paint.getImageData(x, y, 1, 1).data].slice(0, 3)) };
            }",
            json!({ "data": data, "points": points }),
            within(&cancel, AMPLE),
        )
        .expect("the picture is read")
}

/// The key events recorded on macOS, where `ControlOrMeta` is Meta, as they are elsewhere.
fn with_control(outcome: &mut Value) {
    for event in outcome["ok"].as_array_mut().into_iter().flatten() {
        if let Some([_, key, code, number, _, _, control, _, meta, _]) =
            event.as_array_mut().map(Vec::as_mut_slice)
        {
            if key == "Meta" {
                (*key, *code, *number) = (json!("Control"), json!("ControlLeft"), json!(17));
            }
            std::mem::swap(control, meta);
        }
    }
}

/// Runs one recorded scenario and compares every outcome and the requests the site saw.
fn replay(name: &str) {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let golden = golden();
    let scenario = &golden["scenarios"][name];
    let site = Site::start(golden["site"].clone());
    let browser = launch(&chromium);
    let (context, page) = page(&browser, &site);
    let mut report = Report::default();
    let steps = scenario["steps"].as_array().expect("steps");
    for (number, step) in steps.iter().enumerate() {
        let step = step.as_array().expect("a step");
        let runs_out = scenario["outcomes"][number]["error"] == "timeout";
        let got = match run(&context, &page, step, runs_out) {
            Ok(value) => json!({ "ok": value }),
            Err(failure) => {
                let code = code(&failure);
                if scenario["outcomes"][number]["error"] != json!(code) {
                    eprintln!("{name} step {number} {step:?}: {failure}");
                }
                json!({ "error": code })
            }
        };
        let mut want = scenario["outcomes"][number].clone();
        if step[0] == "closerpress" && got == json!({ "ok": 1 }) {
            // The key going down closes the window; whether the key going up is still answered
            // is a race, in Playwright too: 3 of 240 presses ended well there.
            assert_eq!(want, json!({ "error": "failed" }));
            want = got.clone();
        }
        let before = number
            .checked_sub(1)
            .map_or("", |before| steps[before][2].as_str().unwrap_or(""));
        if !cfg!(target_os = "macos") && before.starts_with("ControlOrMeta") {
            with_control(&mut want);
        }
        report.check(|| format!("{name} step {number} {step:?}"), got, want);
    }
    let mut requests = scenario["requests"].as_array().expect("requests").clone();
    if name == "workers" {
        // Playwright lets a shared worker's requests pass unasked; the engine does not.
        let unasked = json!("GET http://denied.test/from-shared");
        let before = requests.len();
        requests.retain(|request| *request != unasked);
        assert_eq!(
            before,
            requests.len() + 1,
            "Playwright let {unasked} through"
        );
    }
    if name == "siteLoginLater" {
        // Playwright answers a site's challenge with the proxy's login; the engine does not.
        let leaked = json!("GET http://site.test/secret authorization=Basic dXNlcjpwYXNz");
        let before = requests.len();
        requests.retain(|request| *request != leaked);
        assert_eq!(before, requests.len() + 1, "Playwright sent {leaked}");
    }
    report.check(
        || format!("{name}: the requests"),
        json!(site.seen()),
        json!(requests),
    );
    browser.close();
    report.finish(name);
}

macro_rules! scenarios {
    ($($test:ident => $name:literal),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                replay($name);
            }
        )*
    };
}

scenarios! {
    navigation_ends_where_playwrights_does => "navigation",
    history_and_fragments_go_as_playwright_goes => "history",
    waiting_for_a_load_ends_as_playwrights_does => "waiting",
    clicks_wait_and_land_as_playwrights_do => "clicks",
    a_click_waits_for_the_navigation_it_starts => "links",
    typing_gives_the_page_the_events_playwright_gives => "typing",
    options_are_chosen_as_playwright_chooses_them => "select",
    frames_of_other_origins_are_read_and_driven => "frames",
    popups_are_pages_of_the_context => "popups",
    a_popup_to_a_refused_address_loads_nothing => "deniedPopup",
    workers_of_every_kind_ask_before_they_fetch => "workers",
    a_preflight_is_answered_as_playwright_answers_it => "cors",
    a_page_sees_the_same_browser_as_under_playwright => "environment",
    a_site_never_gets_the_proxys_login => "siteLoginLater",
    a_click_lands_in_a_frame_of_another_origin => "plainFrames",
    a_page_that_asks_to_stay_is_stayed_on => "unload",
    a_click_on_an_element_that_is_replaced_lands_once => "replaced",
    screenshots_have_playwrights_size_and_colours => "screenshots",
    a_site_login_is_shown_as_the_sites_page => "siteLogin",
    a_click_or_key_that_closes_its_own_window_ends_as_playwrights_does => "selfClose",
    a_frame_without_a_body_gets_no_children => "frameWithoutBody",
    a_frame_without_a_source_does_not_keep_the_network_busy => "emptyFrame",
    a_page_is_not_idle_while_a_frame_of_it_is_not => "busyChild",
    a_navigation_is_not_lost_among_many_of_its_own_document => "manyReplaces",
    every_frame_that_is_drawn_is_masked => "drawnFrames",
    a_masked_screenshot_waits_for_a_frame_without_a_document => "frameNeverLoads",
    a_service_worker_is_not_registered_on_a_secure_origin => "serviceWorker",
}

#[test]
fn chromium_is_started_with_playwrights_arguments() {
    let golden = golden();
    let args = launch_args(true, &[WEBRTC.to_string()], "PROFILE");
    assert_eq!(json!(args), golden["args"]);
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--no-sandbox" || arg == "--disable-setuid-sandbox")
    );
}

#[test]
fn a_frame_of_another_site_is_masked_in_every_screenshot() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = Site::start(json!({
        "http://site.test/pay": { "body": "<body style=margin:0><iframe src=\"http://other.test/card\" style=\"border:0;width:200px;height:60px\"></iframe>" },
        "http://other.test/card": { "body": "<body style=margin:0><input type=password value=4111111111111111 style=\"border:0;width:100px;height:20px;background:rgb(255,0,0)\">" },
    }));
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    page.goto("http://site.test/pay", within(&cancel, AMPLE))
        .expect("opens");
    page.wait_for_load_state(LoadState::Load, within(&cancel, AMPLE))
        .expect("loads");
    let mask = [page.frames()[1].locator(Selector::Css("input".to_string()))];
    for number in 0..30 {
        let picture = page
            .screenshot(None, &mask, within(&cancel, AMPLE))
            .expect("a picture");
        assert_eq!(
            pixels(&page, &picture, &json!([[60, 10], [20, 10]]))["pixels"],
            json!([[255, 0, 255], [255, 0, 255]]),
            "screenshot {number}"
        );
    }
    browser.close();
}

/// A tab behind another is pictured too: its frames must still draw their masks.
#[test]
fn a_tab_behind_another_is_masked_too() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let field = "<body style=margin:0><input type=password value=4111 style=\"border:0;width:100px;height:20px;background:rgb(255,0,0)\">";
    let site = Site::start(json!({
        "http://site.test/pay": { "body": format!("{field}<iframe src=\"http://other.test/card\" style=\"position:absolute;top:100px;left:0;border:0;width:200px;height:60px\"></iframe>") },
        "http://other.test/card": { "body": field },
        "http://site.test/front": { "body": "in front" },
    }));
    let browser = launch(&chromium);
    let (context, behind) = page(&browser, &site);
    let cancel = CancelToken::new();
    let open = |page: &Page, url: &str| {
        page.goto(url, within(&cancel, AMPLE)).expect("opens");
        page.wait_for_load_state(LoadState::Load, within(&cancel, AMPLE))
            .expect("loads");
    };
    open(&behind, "http://site.test/pay");
    let front = context.new_page(within(&cancel, AMPLE)).expect("a tab");
    open(&front, "http://site.test/front");
    for number in 0..5 {
        let mask: Vec<Locator> = behind
            .frames()
            .iter()
            .map(|frame| frame.locator(Selector::Css("input".to_string())))
            .collect();
        let picture = behind
            .screenshot(None, &mask, within(&cancel, AMPLE))
            .expect("a picture");
        assert_eq!(
            pixels(&behind, &picture, &json!([[60, 10], [60, 110]]))["pixels"],
            json!([[255, 0, 255], [255, 0, 255]]),
            "screenshot {number}"
        );
    }
    browser.close();
}

/// A page that works against the covers drawn in it: a field stays covered in the picture.
#[test]
fn a_page_cannot_take_the_cover_off_a_field() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let red = "border:0;width:100px;height:20px;background:rgb(255,0,0)";
    let field = format!("<body style=margin:0><input type=password value=4111 style=\"{red}\">");
    let hides = "<style>x-pw-glass{display:none!important;opacity:0!important}</style>";
    let removes = "<script>new MutationObserver(() => { for (const one of document.querySelectorAll('x-pw-glass')) one.remove(); }).observe(document, { childList: true, subtree: true });</script>";
    let late = format!(
        "<body style=margin:0><input type=password style=\"position:absolute;top:200px\"><script>new MutationObserver(() => {{ if (document.querySelector('x-pw-glass') && !document.querySelector('#late')) {{ const one = document.createElement('input'); one.id = 'late'; one.type = 'password'; one.value = '4111'; one.style = 'position:absolute;top:0;left:0;{red}'; document.body.appendChild(one); }} }}).observe(document, {{ childList: true, subtree: true }});</script>"
    );
    let framed = "<body style=margin:0><iframe src=\"http://other.test/hidden\" style=\"border:0;position:absolute;left:0;top:0;width:200px;height:60px\"></iframe>";
    let site = Site::start(json!({
        "http://site.test/hides": { "body": format!("{hides}{field}") },
        "http://site.test/removes": { "body": format!("{removes}{field}") },
        "http://site.test/late": { "body": late },
        "http://site.test/zoomed": { "body": format!("<style>html{{zoom:2}}</style>{hides}{field}") },
        "http://site.test/turned": { "body": format!("{hides}{field}<style>input{{transform:rotate(90deg);transform-origin:10px 10px}}</style>") },
        "http://site.test/scrolled": { "body": format!("{hides}<body style=margin:0><div style=height:3000px></div><input type=password style=\"position:absolute;left:0;top:1000px;{red}\"><script>scrollTo(0, 1000)</script>") },
        "http://site.test/framed": { "body": framed },
        "http://other.test/hidden": { "body": format!("{hides}{field}") },
    }));
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    let secret = Selector::Css("input[type=\"password\"]".to_string());
    for (name, points) in [
        ("hides", json!([[60, 10], [95, 15]])),
        ("removes", json!([[60, 10], [95, 15]])),
        ("late", json!([[60, 10], [95, 15]])),
        ("zoomed", json!([[60, 10], [190, 35]])),
        ("turned", json!([[10, 60], [5, 80]])),
        ("scrolled", json!([[60, 10], [95, 15]])),
        ("framed", json!([[60, 10], [95, 15]])),
    ] {
        page.goto(&format!("http://site.test/{name}"), within(&cancel, AMPLE))
            .expect("opens");
        page.wait_for_load_state(LoadState::Load, within(&cancel, AMPLE))
            .expect("loads");
        let plain = page
            .screenshot(None, &[], within(&cancel, AMPLE))
            .expect("a picture");
        let seen = pixels(&page, &plain, &points)["pixels"].clone();
        if name != "late" {
            assert_eq!(seen, json!([[255, 0, 0], [255, 0, 0]]), "{name}: the field");
        }
        let picture = page
            .screenshot_without(None, &secret, within(&cancel, AMPLE))
            .expect("a picture");
        assert_eq!(
            pixels(&page, &picture, &points)["pixels"],
            json!([[255, 0, 255], [255, 0, 255]]),
            "{name}"
        );
    }
    browser.close();
}
