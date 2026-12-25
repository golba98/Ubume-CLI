//! The page script's recorded pages, looked into and acted on through the engine.

#![cfg(unix)]

mod browser_engine_common;

use browser_engine_common::*;
use serde_json::{Value, json};
use ubume_agent::browser::engine::{FailureKind, Frame, Page, Selector};
use ubume_core::CancelToken;
use ubume_testkit::{Report, golden_dir, load_golden};

/// A path that names one element, as the page script's parity script writes it.
const DESCRIBE: &str = r##"(element) => {
  const read = (proto, name, of) => Object.getOwnPropertyDescriptor(proto, name).get.call(of);
  const path = [];
  for (let node = element; node && read(Node.prototype, "nodeType", node) === 1;) {
    const parent = read(Node.prototype, "parentNode", node);
    let index = 0;
    for (let before = node; before = read(Node.prototype, "previousSibling", before);) index++;
    path.unshift(read(Node.prototype, "nodeName", node).toLowerCase() + ":" + index);
    if (parent && read(Node.prototype, "nodeType", parent) === 11) { path.unshift("#shadow"); node = parent.host; }
    else node = parent;
  }
  return path.join("/");
}"##;

/// The log, focus, selection and fields of a document.
const DUMP: &str = r##"() => {
  const describe = DESCRIBE;
  const elements = [];
  const walk = (root) => { const all = root === document ? Document.prototype.querySelectorAll : DocumentFragment.prototype.querySelectorAll;
    for (const e of all.call(root, "*")) {
      elements.push(e);
      const shadow = e instanceof Element ? Object.getOwnPropertyDescriptor(Element.prototype, "shadowRoot").get.call(e) : null;
      if (shadow) walk(shadow);
    } };
  walk(document);
  let active = document.activeElement;
  while (active && active.shadowRoot && active.shadowRoot.activeElement) active = active.shadowRoot.activeElement;
  const attribute = (e, name) => Element.prototype.getAttribute.call(e, name);
  const content = (e) => Object.getOwnPropertyDescriptor(Node.prototype, "textContent").get.call(e);
  const fields = [];
  for (const e of elements) {
    if (e instanceof HTMLInputElement) fields.push([describe(e), e.value, e.checked, attribute(e, "style")]);
    else if (e instanceof HTMLTextAreaElement) fields.push([describe(e), e.value, attribute(e, "style")]);
    else if (e instanceof HTMLSelectElement) fields.push([describe(e), [...e.options].map((o) => o.selected)]);
    else if (e instanceof Element && Element.prototype.hasAttribute.call(e, "contenteditable")) fields.push([describe(e), content(e), attribute(e, "style")]);
  }
  return {
    log: document.documentElement.getAttribute("data-log"),
    active: active ? describe(active) : null,
    selected: String(getSelection()),
    range: active && typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd] : null,
    fields,
  };
}"##;

fn selector(value: &Value) -> Selector {
    let text = |name: &str| value[name].as_str().unwrap_or("").to_string();
    if value["role"].is_string() {
        Selector::Role {
            role: text("role"),
            name: text("name"),
        }
    } else if value["text"].is_string() {
        Selector::Text(text("text"))
    } else if value["ariaRef"].is_string() {
        Selector::AriaRef(text("ariaRef"))
    } else {
        Selector::Css(text("css"))
    }
}

fn query(frame: &Frame, wanted: &Value) -> Value {
    let cancel = CancelToken::new();
    let found = frame.locator(selector(wanted));
    let answer = found.count(within(&cancel, AMPLE)).and_then(|count| {
        (0..count)
            .map(|at| {
                found
                    .nth(at)
                    .evaluate(DESCRIBE, Value::Null, within(&cancel, AMPLE))
            })
            .collect::<Result<Vec<_>, _>>()
    });
    answer.map_or_else(|_| json!("error"), Value::Array)
}

/// The recorded pages with an `autofocus`.
const WITH_AUTOFOCUS: [&str; 3] = ["animations-shot", "dialogs", "focus-active"];

/// Ends once the page was drawn.
const DRAWN: &str = "() => new Promise((drawn) =>
  requestAnimationFrame(() => requestAnimationFrame(() => drawn(null))))";

fn open(page: &Page, name: &str) {
    let cancel = CancelToken::new();
    let limit = within(&cancel, AMPLE);
    page.goto(&format!("http://site.test/{name}.html"), limit)
        .unwrap_or_else(|failure| panic!("{name}: {failure}"));
    page.wait_for_load_state(ubume_agent::browser::engine::LoadState::Load, limit)
        .unwrap_or_else(|failure| panic!("{name}: {failure}"));
    // Chromium gives the focus an `autofocus` asks for when it draws the page, which a busy
    // computer does later than the pause below.
    if WITH_AUTOFOCUS.contains(&name) {
        page.main_frame()
            .evaluate(DRAWN, Value::Null, limit)
            .unwrap_or_else(|failure| panic!("{name}: {failure}"));
    }
    std::thread::sleep(std::time::Duration::from_millis(30));
}

/// Gives the dump an untouched `getAttribute` and field value, from a frame of its own: a
/// page may have replaced those of its own world, where `Frame::evaluate` runs. The parity
/// script dumps from an isolated world, which the engine's interface does not offer.
const UNTOUCHED: &str = r##"() => {
  const frame = Document.prototype.createElement.call(document, "iframe");
  Node.prototype.appendChild.call(document.documentElement, frame);
  const own = frame.contentWindow;
  Element.prototype.getAttribute = own.Element.prototype.getAttribute;
  Object.defineProperty(HTMLInputElement.prototype, "value",
    Object.getOwnPropertyDescriptor(own.HTMLInputElement.prototype, "value"));
  Node.prototype.removeChild.call(document.documentElement, frame);
}"##;

fn dumps(page: &Page, name: &str) -> Value {
    let cancel = CancelToken::new();
    let dump = DUMP.replace("describe = DESCRIBE", &format!("describe = {DESCRIBE}"));
    Value::Array(
        page.frames()
            .iter()
            .map(|frame| {
                let evaluate = |script: &str| {
                    frame
                        .evaluate(script, Value::Null, within(&cancel, AMPLE))
                        .unwrap_or_else(|failure| panic!("{failure}"))
                };
                if name == "hostile-globals" {
                    evaluate(UNTOUCHED);
                }
                evaluate(&dump)
            })
            .collect(),
    )
}

/// The sites of the recorded pages.
fn pages() -> Value {
    let folder = golden_dir("agent").join("browser_pages");
    let files = std::fs::read_dir(&folder)
        .unwrap_or_else(|error| panic!("the page script's pages: {error}"));
    let pages = files.map(|file| {
        let file = file.expect("a file");
        let body = std::fs::read_to_string(file.path()).expect("a page");
        let name = file.file_name().to_string_lossy().into_owned();
        (format!("http://site.test/{name}"), json!({ "body": body }))
    });
    Value::Object(pages.collect())
}

/// How many tests share the recorded pages, each with a browser of its own.
const PARTS: usize = 3;

fn compare_recorded_pages(part: usize) {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let golden: Vec<Value> = load_golden("agent", "browser_page.json");
    let site = Site::start(pages());
    let mut browser = launch(&chromium);
    let mut opened = 0;
    let mut report = Report::default();
    for recorded in golden.iter().skip(part).step_by(PARTS) {
        // Contexts end with their browser only: together their pages would fill the memory.
        if opened > 20 {
            browser.close();
            browser = launch(&chromium);
            opened = 0;
        }
        opened += 1 + recorded["actions"].as_array().map_or(0, Vec::len);
        let name = recorded["page"].as_str().expect("a name");
        let (context, page) = page(&browser, &site);
        open(&page, name);
        let frames = page.frames();
        for (index, wanted) in recorded["frames"]
            .as_array()
            .expect("frames")
            .iter()
            .enumerate()
        {
            let cancel = CancelToken::new();
            let what = |part: &str| format!("{name}, frame {index}: {part}");
            let Some(frame) = frames.get(index) else {
                report.check(|| what("there"), false, true);
                continue;
            };
            let body = frame.locator(Selector::Css("body".to_string()));
            for (key, depth) in [("full", None), ("depth8", Some(8))] {
                let got = body
                    .aria_snapshot(depth, within(&cancel, AMPLE))
                    .unwrap_or_else(|_| json!("error"));
                report.check(|| what(key), got, wanted[key].clone());
            }
            for reference in wanted["refs"].as_array().expect("refs") {
                let got = query(frame, &json!({ "ariaRef": reference[0] }));
                report.check(
                    || what(&format!("reference {}", reference[0])),
                    got,
                    reference[1].clone(),
                );
            }
            let every = query(frame, &json!({ "css": "*" }));
            let all = every.as_array().expect("every element");
            for element in wanted["elements"].as_array().expect("elements") {
                let Some(at) = all.iter().position(|found| *found == element["at"]) else {
                    report.check(|| what(&format!("{}", element["at"])), false, true);
                    continue;
                };
                let got = frame
                    .locator(Selector::Css("*".to_string()))
                    .nth(at)
                    .aria_snapshot(Some(1), within(&cancel, AMPLE))
                    .unwrap_or_else(|_| json!("error"));
                report.check(
                    || what(&format!("snapshot of {}", element["at"])),
                    got,
                    element["snap"].clone(),
                );
            }
            for asked in wanted["queries"].as_array().expect("queries") {
                report.check(
                    || what(&format!("query {}", asked[0])),
                    query(frame, &asked[0]),
                    asked[1].clone(),
                );
            }
        }
        drop(context);
        for recorded in recorded["actions"].as_array().into_iter().flatten() {
            let action = &recorded["action"];
            let kind = action[0].as_str().expect("a kind");
            // The engine offers no hover, selection or focus: nothing of the browser tools does.
            if matches!(kind, "hover" | "selectText" | "focus") {
                continue;
            }
            let (context, page) = browser_engine_common::page(&browser, &site);
            open(&page, name);
            let cancel = CancelToken::new();
            // Little time only where the reference ran out of it too: on a busy computer an
            // action that works may take seconds.
            let runs_out =
                recorded["result"] == "timeout" || !recorded["result"]["covered"].is_null();
            let limit = within(&cancel, if runs_out { 3000 } else { 15_000 });
            let index = action[3].as_u64().unwrap_or(0) as usize;
            let target = page.frames()[index].locator(selector(&json!({ "css": action[1] })));
            let text = action[2].as_str().unwrap_or("");
            let result = match kind {
                "click" => target.click(limit),
                "fill" => target.fill(text, limit),
                "type" => target.press_sequentially(text, limit),
                "press" => target.press(text, limit),
                "select" => target.select_options(action[2].clone(), limit),
                other => panic!("unknown action {other}"),
            };
            let got = match result {
                Ok(()) => json!("done"),
                Err(failure) if failure.kind != FailureKind::Timeout => json!("error"),
                Err(failure) => failure
                    .message
                    .split_once(": ")
                    .and_then(|(_, why)| why.strip_suffix(" intercepts pointer events"))
                    .map_or_else(|| json!("timeout"), |by| json!({ "covered": by })),
            };
            let what = format!("{name}: {action}");
            // The engine does not hand back the chosen values; the fields below show them.
            let want = match &recorded["result"] {
                Value::Object(done) if done.contains_key("values") => json!("done"),
                other => other.clone(),
            };
            report.check(|| what.clone(), got, want);
            std::thread::sleep(std::time::Duration::from_millis(20));
            let after: Vec<Value> = recorded["after"].as_array().expect("after").clone();
            report.check(
                || format!("{what}: after"),
                dumps(&page, name),
                Value::Array(after),
            );
            drop(context);
        }
    }
    browser.close();
    report.finish("the recorded pages");
}

#[test]
fn the_recorded_pages_are_seen_and_changed_as_playwright_does() {
    compare_recorded_pages(0);
}

#[test]
fn the_recorded_pages_are_seen_and_changed_as_playwright_does_second_part() {
    compare_recorded_pages(1);
}

#[test]
fn the_recorded_pages_are_seen_and_changed_as_playwright_does_third_part() {
    compare_recorded_pages(2);
}

#[test]
fn a_selector_engine_that_is_left_out_is_refused() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site =
        Site::start(json!({ "http://site.test/": { "body": "<div><button>b</button></div>" } }));
    let browser = launch(&chromium);
    let (_context, page) = page(&browser, &site);
    let cancel = CancelToken::new();
    let limit = within(&cancel, AMPLE);
    page.goto("http://site.test/", limit).expect("the page");
    let failure = page
        .main_frame()
        .locator(Selector::Css("div >> role=button".to_string()))
        .count(limit)
        .expect_err("refused");
    assert!(
        failure.message.contains("Unknown engine \"role\""),
        "{failure}"
    );
    browser.close();
}
