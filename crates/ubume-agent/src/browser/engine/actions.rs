//! Clicking, typing and choosing, in Playwright's order: the element's states, scrolling, the
//! point, what is hit there, the input, the check that it hit, and the navigations it started.

use std::time::Duration;

use ubume_json::{Value, json};

use super::locator::{Element, Fault, Locator, retry};
use super::page::{Page, live};
use super::{Failure, FailureKind, Limit, keys};

/// The pauses between the tries of an action on one element, in milliseconds.
const TRIES: [u64; 5] = [0, 20, 100, 100, 500];

/// Where each try scrolls the element to; the first leaves the choice to Chromium.
const SCROLLS: [Option<(&str, &str)>; 4] = [
    None,
    Some(("end", "end")),
    Some(("center", "center")),
    Some(("start", "start")),
];

/// How one try ended.
pub(super) enum Try {
    Done,
    /// The element left the document: find it again.
    NotConnected,
    /// Not yet possible, with the reason: try again.
    Not(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The reason in an answer of the page script that is not `"done"` or nothing.
fn refusal(answer: &Value) -> Option<Try> {
    match answer {
        Value::String(text) if text == "error:notconnected" => Some(Try::NotConnected),
        Value::String(text) if text == "error:notvisible" => {
            Some(Try::Not("element is not visible".to_string()))
        }
        Value::String(text) if text == "error:optionsnotfound" => {
            Some(Try::Not("did not find some options".to_string()))
        }
        Value::String(text) if text == "error:optionnotenabled" => {
            Some(Try::Not("option being selected is not enabled".to_string()))
        }
        Value::Object(found) => found
            .get("missingState")
            .and_then(Value::as_str)
            .map(|state| Try::Not(format!("element is not {state}"))),
        _ => None,
    }
}

/// Before input, a document that went away is an element that did.
fn gone<T>(result: Result<T, Fault>) -> Result<Result<T, Try>, Fault> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(Fault::Gone(_)) => Ok(Err(Try::NotConnected)),
        Err(fatal) => Err(fatal),
    }
}

macro_rules! or_return {
    ($result:expr) => {
        match gone($result)? {
            Ok(value) => value,
            Err(end) => return Ok(end),
        }
    };
}

/// The box of an element in the coordinates of the page's viewport.
pub(super) fn bounding_box(element: &Element, limit: Limit<'_>) -> Result<Option<Rect>, Fault> {
    let model = match element.command(
        "DOM.getBoxModel",
        json!({ "objectId": element.object }),
        limit,
    ) {
        Ok(model) => model,
        Err(Fault::Gone(_)) => return Ok(None),
        Err(fatal) => return Err(fatal),
    };
    let quad = corners(&model["model"]["border"]);
    let (min, max) = bounds(&quad);
    let Some(offset) = frame_offset(element, limit)? else {
        return Ok(None);
    };
    Ok(Some(Rect {
        x: min.x + offset.x,
        y: min.y + offset.y,
        width: max.x - min.x,
        height: max.y - min.y,
    }))
}

/// The part of an element's box that its frames let through, in the coordinates of the page's
/// viewport; None when nothing of it is drawn.
pub(super) fn framed_box(element: &Element, limit: Limit<'_>) -> Result<Option<Rect>, Fault> {
    let Some(mut seen) = bounding_box(element, limit)? else {
        return Ok(None);
    };
    let page = &element.frame.page;
    let main = page.main_frame().id;
    let mut at = element.frame.id.clone();
    while at != main {
        let holder = frame_element(element, &at, limit)?;
        let Some(frame) = bounding_box(&holder, limit)? else {
            return Ok(None);
        };
        let right = (seen.x + seen.width).min(frame.x + frame.width);
        let bottom = (seen.y + seen.height).min(frame.y + frame.height);
        seen.x = seen.x.max(frame.x);
        seen.y = seen.y.max(frame.y);
        seen.width = right - seen.x;
        seen.height = bottom - seen.y;
        at = holder.frame.id.clone();
    }
    Ok((seen.width > 0.0 && seen.height > 0.0).then_some(seen))
}

fn corners(quad: &Value) -> [Point; 4] {
    let at = |index: usize| quad[index].as_f64().unwrap_or(0.0);
    [0, 2, 4, 6].map(|from| Point {
        x: at(from),
        y: at(from + 1),
    })
}

fn bounds(quad: &[Point; 4]) -> (Point, Point) {
    let start = (quad[0], quad[0]);
    quad.iter().fold(start, |(min, max), point| {
        (
            Point {
                x: min.x.min(point.x),
                y: min.y.min(point.y),
            },
            Point {
                x: max.x.max(point.x),
                y: max.y.max(point.y),
            },
        )
    })
}

/// Where the document that a session measures from lies in the page: nowhere for the page's
/// own, and at its `<iframe>` for a frame of another process.
fn frame_offset(element: &Element, limit: Limit<'_>) -> Result<Option<Point>, Fault> {
    let root = {
        let state = element.connection().lock();
        let page = live(&state, &element.frame.page.target).map_err(Fault::Fatal)?;
        let mut at = element.frame.id.clone();
        loop {
            if at == page.main {
                break None;
            }
            let Some(frame) = page.frames.get(&at) else {
                return Ok(None);
            };
            if frame.session.as_deref() == Some(&element.session) {
                break Some(at);
            }
            match &frame.parent {
                Some(parent) => at = parent.clone(),
                None => break None,
            }
        }
    };
    let Some(root) = root else {
        return Ok(Some(Point { x: 0.0, y: 0.0 }));
    };
    let holder = frame_element(element, &root, limit)?;
    Ok(bounding_box(&holder, limit)?.map(|found| Point {
        x: found.x,
        y: found.y,
    }))
}

/// The `<iframe>` element that shows `frame`, in the isolated world of the frame above.
/// `near` is any element of the page.
fn frame_element(near: &Element, frame: &str, limit: Limit<'_>) -> Result<Element, Fault> {
    let parent = {
        let state = near.connection().lock();
        live(&state, &near.frame.page.target)
            .map_err(Fault::Fatal)?
            .frames
            .get(frame)
            .and_then(|found| found.parent.clone())
    };
    let parent = parent.ok_or_else(|| Fault::Fatal(Failure::failed("Frame was detached")))?;
    let parent = near.frame.page.frame(parent);
    let (session, context) = parent.utility(limit)?;
    let owner = near.connection().call(
        &session,
        "DOM.getFrameOwner",
        json!({ "frameId": frame }),
        limit,
    )?;
    let node = near.connection().call(
        &session,
        "DOM.resolveNode",
        json!({ "backendNodeId": owner["backendNodeId"], "executionContextId": context }),
        limit,
    )?;
    let object = node["object"]["objectId"]
        .as_str()
        .ok_or_else(|| Fault::Gone("Unable to adopt element".to_string()))?;
    Ok(Element {
        frame: parent,
        session,
        context,
        object: object.to_string(),
    })
}

/// Scrolls the element into view and gives the reason when it cannot.
pub(super) fn scroll_into_view(
    element: &Element,
    limit: Limit<'_>,
) -> Result<Option<Value>, Fault> {
    match element.command(
        "DOM.scrollIntoViewIfNeeded",
        json!({ "objectId": element.object }),
        limit,
    ) {
        Ok(_) => Ok(None),
        Err(Fault::Gone(why)) if why.contains("Node does not have a layout object") => {
            Ok(Some(json!("error:notvisible")))
        }
        Err(Fault::Gone(why)) if why.contains("Node is detached from document") => {
            Ok(Some(json!("error:notconnected")))
        }
        Err(fault) => Err(fault),
    }
}

/// The size of the page's viewport.
pub(super) fn viewport(page: &Page, limit: Limit<'_>) -> Result<(f64, f64), Fault> {
    let size = main_value(page, "({ width: innerWidth, height: innerHeight })", limit)?;
    Ok((
        size["width"].as_f64().unwrap_or(0.0),
        size["height"].as_f64().unwrap_or(0.0),
    ))
}

/// An expression's value in the isolated world of the main frame.
pub(super) fn main_value(page: &Page, expression: &str, limit: Limit<'_>) -> Result<Value, Fault> {
    let (session, context) = page.main_frame().utility(limit)?;
    let mut answer = page.connection.call(
        &session,
        "Runtime.evaluate",
        json!({ "expression": expression, "contextId": context, "returnByValue": true }),
        limit,
    )?;
    Ok(answer["result"]["value"].take())
}

/// The middle of the first visible part of the element, rounded to hundredths.
fn clickable_point(element: &Element, limit: Limit<'_>) -> Result<Result<Point, Try>, Fault> {
    let not_visible = || Ok(Err(Try::Not("element is not visible".to_string())));
    let quads = match element.command(
        "DOM.getContentQuads",
        json!({ "objectId": element.object }),
        limit,
    ) {
        Ok(quads) => quads,
        Err(Fault::Gone(_)) => return not_visible(),
        Err(fatal) => return Err(fatal),
    };
    let (width, height) = viewport(&element.frame.page, limit)?;
    let Some(offset) = frame_offset(element, limit)? else {
        return not_visible();
    };
    let quads: Vec<[Point; 4]> = quads["quads"]
        .as_array()
        .into_iter()
        .flatten()
        .map(corners)
        .collect();
    if quads.is_empty() {
        return not_visible();
    }
    let inside = quads.into_iter().find_map(|quad| {
        let quad = quad.map(|point| Point {
            x: (point.x + offset.x).clamp(0.0, width),
            y: (point.y + offset.y).clamp(0.0, height),
        });
        (area(&quad) > 0.99).then_some(quad)
    });
    let Some(quad) = inside else {
        return Ok(Err(Try::Not(
            "element is outside of the viewport".to_string(),
        )));
    };
    Ok(Ok(middle(&quad)))
}

fn area(quad: &[Point; 4]) -> f64 {
    let twice: f64 = (0..4)
        .map(|at| {
            let (from, to) = (quad[at], quad[(at + 1) % 4]);
            from.x * to.y - to.x * from.y
        })
        .sum();
    (twice / 2.0).abs()
}

fn middle(quad: &[Point; 4]) -> Point {
    let round = |value: f64| (value * 100.0).trunc() / 100.0;
    Point {
        x: round(quad.iter().map(|point| point.x / 4.0).sum()),
        y: round(quad.iter().map(|point| point.y / 4.0).sum()),
    }
}

fn hit_refusal(answer: &Value) -> Option<Try> {
    match answer {
        Value::String(text) if text == "done" => None,
        Value::String(text) if text == "error:notconnected" => Some(Try::NotConnected),
        Value::String(text) => Some(Try::Not(format!("{text} intercepts pointer events"))),
        other => other["hitTargetDescription"]
            .as_str()
            .map(|by| Try::Not(format!("{by} intercepts pointer events"))),
    }
}

/// Whether every frame on the way to the element is what is hit at `point`, and where that
/// point lies inside the element's own frame (unknown under a transformed frame).
fn check_frames(
    element: &Element,
    point: Point,
    limit: Limit<'_>,
) -> Result<Result<Option<Point>, Try>, Fault> {
    let page = &element.frame.page;
    let mut at = element.frame.id.clone();
    // The `<iframe>` of each frame from the element's outwards, with the point in its parent.
    let mut steps: Vec<(Element, Rect, Point)> = Vec::new();
    loop {
        if at == page.main_frame().id {
            break;
        }
        let holder = frame_element(element, &at, limit)?;
        let found = bounding_box(&holder, limit)?;
        let style = holder.script(
            "function(frame) { return this.describeIFrameStyle(frame); }",
            &[],
            true,
            limit,
        );
        let (Some(found), Ok(style)) = (found, style) else {
            return Ok(Err(Try::NotConnected));
        };
        if style == json!("error:notconnected") {
            return Ok(Err(Try::NotConnected));
        }
        if style == json!("transformed") {
            return Ok(Ok(None));
        }
        let inner = Point {
            x: style["left"].as_f64().unwrap_or(0.0),
            y: style["top"].as_f64().unwrap_or(0.0),
        };
        at = holder.frame.id.clone();
        steps.push((holder, found, inner));
    }
    // From the page inwards: each `<iframe>` must be hit where the point falls on it.
    let inside = |step: Option<&(Element, Rect, Point)>| match step {
        Some((_, found, inner)) => Point {
            x: point.x - found.x - inner.x,
            y: point.y - found.y - inner.y,
        },
        None => point,
    };
    for (index, (holder, _, _)) in steps.iter().enumerate().rev() {
        let in_parent = inside(steps.get(index + 1));
        let hit = holder.script(
            "function(frame, point) { return this.expectHitTarget(point, frame); }",
            &[json!({ "x": in_parent.x, "y": in_parent.y })],
            true,
            limit,
        )?;
        if let Some(end) = hit_refusal(&hit) {
            return Ok(Err(end));
        }
    }
    Ok(Ok(Some(inside(steps.first()))))
}

impl Page {
    /// Waits for a navigation of the page that is under way to be settled.
    pub(super) fn settled(&self, limit: Limit<'_>) -> Result<(), Fault> {
        let mut since = None;
        self.connection
            .wait(limit, |state| {
                let page = match live(state, &self.target) {
                    Ok(page) => page,
                    Err(failure) => return Some(Err(failure)),
                };
                let frame = page.frames.get(&page.main)?;
                let since = *since.get_or_insert(frame.navigation_count);
                (frame.pending.is_none() || frame.navigation_count > since).then_some(Ok(()))
            })
            .map_err(Fault::Fatal)
    }

    /// Runs `act` and then waits for every navigation of the main frame that it asked for.
    fn awaiting_navigations<T>(
        &self,
        limit: Limit<'_>,
        act: impl FnOnce() -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let asked = {
            let state = self.connection.lock();
            let page = live(&state, &self.target).map_err(Fault::Fatal)?;
            page.frames.get(&page.main).map_or(0, |frame| frame.asked)
        };
        let result = act()?;
        // An answer from Chromium after the input means its news of the input has arrived.
        if let Err(failure) = self.call("Page.enable", json!({}), limit)
            && live(&self.connection.lock(), &self.target).is_ok()
        {
            return Err(Fault::Fatal(failure));
        }
        self.connection
            .wait(limit, |state| {
                let Ok(page) = live(state, &self.target) else {
                    return Some(Ok(()));
                };
                let frame = page.frames.get(&page.main)?;
                let settled = frame.asked == asked
                    || frame.asked_at.is_none_or(|at| frame.navigation_count > at);
                settled.then_some(Ok(()))
            })
            .map_err(Fault::Fatal)?;
        Ok(result)
    }

    /// Moves to the point, presses and releases, sent together as Playwright sends them.
    fn mouse_click(&self, point: Point, limit: Limit<'_>) -> Result<(), Fault> {
        let session = self.session().map_err(Fault::Fatal)?;
        let event = |kind: &str, button: &str, buttons: u32| {
            json!({ "type": kind, "button": button, "buttons": buttons,
                    "x": point.x, "y": point.y, "modifiers": 0 })
        };
        let mut moved = event("mouseMoved", "none", 0);
        moved["force"] = json!(0);
        let mut pressed = event("mousePressed", "left", 1);
        pressed["clickCount"] = json!(1);
        pressed["force"] = json!(0.5);
        let mut released = event("mouseReleased", "left", 0);
        released["clickCount"] = json!(1);
        let done = self.connection.call_all(
            &session,
            vec![
                ("Input.dispatchMouseEvent", moved),
                ("Input.dispatchMouseEvent", pressed),
                ("Input.dispatchMouseEvent", released),
            ],
            limit,
        );
        match done {
            Ok(()) => Ok(()),
            // The click closed its own window: word of that can overtake the answers to all
            // three. In Playwright the click then fails, and ends well when they are first.
            // A page that was gone before gets another refusal, from Chromium.
            Err(failure) if failure.kind == FailureKind::Closed && self.closed_alone() => Ok(()),
            Err(failure) => Err(Fault::Fatal(failure)),
        }
    }

    /// Whether the page was closed, and neither it nor the browser went down.
    fn closed_alone(&self) -> bool {
        let state = self.connection.lock();
        state.closed.is_none()
            && state
                .pages
                .get(&self.target)
                .is_some_and(|page| page.closed && !page.crashed)
    }
}

/// Tries an action on one element until it is possible. `false` when the element left the
/// document before anything was done. When the time is up, wherever that is noticed, the
/// failure says what was in the way at the last try.
pub(super) fn on_element(
    element: &Element,
    checks: bool,
    limit: Limit<'_>,
    attempt: impl FnMut(usize) -> Result<Try, Fault>,
) -> Result<bool, Failure> {
    let mut reason = String::new();
    try_on_element(element, checks, limit, attempt, &mut reason).map_err(|mut failure| {
        if failure.kind == FailureKind::Timeout && !reason.is_empty() {
            failure.message = format!("{}: {reason}", failure.message);
        }
        failure
    })
}

fn try_on_element(
    element: &Element,
    checks: bool,
    limit: Limit<'_>,
    mut attempt: impl FnMut(usize) -> Result<Try, Fault>,
    reason: &mut String,
) -> Result<bool, Failure> {
    let mut number = 0;
    loop {
        let pause = if number == 0 {
            0
        } else {
            TRIES[(number - 1).min(TRIES.len() - 1)]
        };
        element
            .connection()
            .pause(Duration::from_millis(pause), limit)?;
        if checks {
            element
                .frame
                .page
                .settled(limit)
                .map_err(Fault::into_failure)?;
        }
        match attempt(number).map_err(Fault::into_failure)? {
            Try::Done => return Ok(true),
            Try::NotConnected => return Ok(false),
            Try::Not(why) => *reason = why,
        }
        number += 1;
    }
}

/// One try at a click.
fn click_once(element: &Element, number: usize, limit: Limit<'_>) -> Result<Try, Fault> {
    let page = element.frame.page.clone();
    let force = SCROLLS[number % SCROLLS.len()];
    let scroll = |limit| -> Result<Option<Value>, Fault> {
        let Some((block, inline)) = force else {
            return scroll_into_view(element, limit);
        };
        element.read(
            "function(options) { if (this.nodeType === 1) this.scrollIntoView(options); }",
            json!([{ "value": { "block": block, "inline": inline } }]),
            limit,
        )?;
        Ok(None)
    };
    if element.frame.id != page.main_frame().id {
        match scroll(limit) {
            Ok(_) | Err(Fault::Gone(_)) => {}
            Err(fatal) => return Err(fatal),
        }
    }
    let states = or_return!(element.script(
        "function(node, states) { return this.checkElementStates(node, states); }",
        &[json!(["visible", "enabled", "stable"])],
        true,
        limit,
    ));
    if let Some(end) = refusal(&states) {
        return Ok(end);
    }
    if let Some(end) = or_return!(scroll(limit)).as_ref().and_then(refusal) {
        return Ok(end);
    }
    let point = match or_return!(clickable_point(element, limit)) {
        Ok(point) => point,
        Err(end) => return Ok(end),
    };
    let own = match or_return!(check_frames(element, point, limit)) {
        Ok(own) => own,
        Err(end) => return Ok(end),
    };
    let own = own.map_or(Value::Null, |own| json!({ "x": own.x, "y": own.y }));
    let interceptor = or_return!(element.script(
        "function(node, point) { return this.setupHitTargetInterceptor(node, 'mouse', point, false); }",
        &[own],
        false,
        limit,
    ));
    let Some(interceptor) = interceptor["objectId"].as_str() else {
        let answer = &interceptor["value"];
        return Ok(hit_refusal(answer).unwrap_or(Try::NotConnected));
    };
    let stop = || {
        element.command(
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": "function() { return this.stop(); }",
                "objectId": interceptor,
                "returnByValue": true
            }),
            limit,
        )
    };
    let mut stopped = false;
    let result = page.awaiting_navigations(limit, || {
        page.mouse_click(point, limit)?;
        stopped = true;
        // A document that went with the click has nothing left to say about it.
        match stop() {
            Ok(answer) => Ok(hit_refusal(&answer["result"]["value"]).unwrap_or(Try::Done)),
            Err(Fault::Gone(_)) => Ok(Try::Done),
            // The click closed its own window.
            Err(Fault::Fatal(failure)) if failure.kind == FailureKind::Closed => Ok(Try::Done),
            Err(fatal) => Err(fatal),
        }
    });
    if !stopped {
        let _ = stop();
    }
    // After the input nothing may send the click a second time.
    match result {
        Err(Fault::Gone(why)) => Err(Fault::Fatal(Failure::failed(why))),
        other => other,
    }
}

impl Locator {
    pub fn click(&self, limit: Limit<'_>) -> Result<(), Failure> {
        self.with(limit, true, |element| {
            let done = on_element(element, true, limit, |number| {
                click_once(element, number, limit)
            });
            Ok(done.map_err(Fault::Fatal)?.then_some(()))
        })
    }

    /// Replaces the text of a field.
    pub fn fill(&self, text: &str, limit: Limit<'_>) -> Result<(), Failure> {
        self.with(limit, true, |element| {
            let done = on_element(element, true, limit, |_| {
                let states = or_return!(element.script(
                    "function(node, states) { return this.checkElementStates(node, states); }",
                    &[json!(["visible", "enabled", "editable"])],
                    true,
                    limit,
                ));
                if let Some(end) = refusal(&states) {
                    return Ok(end);
                }
                let answer = or_return!(element.script(
                    "function(node, value) { return this.fill(node, value); }",
                    &[json!(text)],
                    true,
                    limit,
                ));
                if answer == json!("needsinput") {
                    let page = &element.frame.page;
                    if text.is_empty() {
                        keys::press(page, "Delete", limit)
                    } else {
                        keys::insert_text(page, text, limit)
                    }
                    .map_err(Fault::Fatal)?;
                    return Ok(Try::Done);
                }
                Ok(refusal(&answer).unwrap_or(Try::Done))
            });
            Ok(done.map_err(Fault::Fatal)?.then_some(()))
        })
    }

    /// Focuses the element; `false` when it has left the document.
    fn focus(element: &Element, limit: Limit<'_>) -> Result<bool, Fault> {
        let answer = element.script(
            "function(node) { return this.focusNode(node, true); }",
            &[],
            true,
            limit,
        );
        match answer {
            Ok(answer) => Ok(answer != json!("error:notconnected")),
            Err(Fault::Gone(_)) => Ok(false),
            Err(fatal) => Err(fatal),
        }
    }

    /// Presses a key or chord on the element, and waits for the navigations it starts.
    pub fn press(&self, key: &str, limit: Limit<'_>) -> Result<(), Failure> {
        self.with(limit, true, |element| {
            let page = &element.frame.page;
            page.awaiting_navigations(limit, || {
                if !Locator::focus(element, limit)? {
                    return Ok(None);
                }
                keys::press(page, key, limit).map_err(Fault::Fatal)?;
                Ok(Some(()))
            })
        })
    }

    /// Types text after what the field holds, one key at a time.
    pub fn press_sequentially(&self, text: &str, limit: Limit<'_>) -> Result<(), Failure> {
        self.with(limit, true, |element| {
            if !Locator::focus(element, limit)? {
                return Ok(None);
            }
            keys::type_text(&element.frame.page, text, limit).map_err(Fault::Fatal)?;
            Ok(Some(()))
        })
    }

    /// Chooses options of a `<select>`: each `{ "value": … }` or `{ "label": … }`.
    pub fn select_options(&self, options: Value, limit: Limit<'_>) -> Result<(), Failure> {
        self.with(limit, true, |element| {
            let done = on_element(element, true, limit, |_| {
                let states = or_return!(element.script(
                    "function(node, states) { return this.checkElementStates(node, states); }",
                    &[json!(["visible", "enabled"])],
                    true,
                    limit,
                ));
                if let Some(end) = refusal(&states) {
                    return Ok(end);
                }
                let answer = or_return!(element.script(
                    "function(node, options) { return this.selectOptions(node, options); }",
                    std::slice::from_ref(&options),
                    true,
                    limit,
                ));
                Ok(refusal(&answer).unwrap_or(Try::Done))
            });
            Ok(done.map_err(Fault::Fatal)?.then_some(()))
        })
    }

    pub fn wait_visible(&self, limit: Limit<'_>) -> Result<(), Failure> {
        // The pauses of `backoff`, but with its checks for a navigation under way.
        retry(
            &self.frame.page.connection,
            limit,
            &[0, 20, 50, 100, 100, 500],
            || {
                self.frame.page.settled(limit)?;
                let found = self.resolve(limit)?;
                let element = match found.elements.as_slice() {
                    [] => return Ok(None),
                    [element] => element,
                    several => {
                        return Err(Fault::Fatal(Failure::failed(format!(
                            "strict mode violation: locator resolved to {} elements",
                            several.len()
                        ))));
                    }
                };
                let state = element.script(
                    "function(node) { return this.elementState(node, 'visible'); }",
                    &[],
                    true,
                    limit,
                )?;
                Ok((state["matches"] == json!(true)).then_some(()))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_the_middle_of_a_quad_in_hundredths() {
        let quad = corners(&json!([0, 0, 10, 0, 10, 5.001, 0, 5.001]));
        assert_eq!(middle(&quad), Point { x: 5.0, y: 2.5 });
        assert!((area(&quad) - 50.01).abs() < 1e-9);
    }

    #[test]
    fn only_done_is_not_a_refusal_at_the_hit_target() {
        assert!(hit_refusal(&json!("done")).is_none());
        assert!(matches!(
            hit_refusal(&json!("error:notconnected")),
            Some(Try::NotConnected)
        ));
        for answer in [json!("<div/>"), json!({ "hitTargetDescription": "<div/>" })] {
            assert!(
                matches!(hit_refusal(&answer), Some(Try::Not(why)) if why == "<div/> intercepts pointer events")
            );
        }
    }
}
