//! Finding elements again at each use, as Playwright's locators do, and reading from them.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ubume_json::{Value, json};

use crate::browser::page::SOURCE as PAGE_SCRIPT;

use super::connection::Connection;
use super::page::Frame;
use super::{Failure, FailureKind, Limit};

/// The pauses between the looks for an element, in milliseconds. The last one repeats.
const LOOKS: [u64; 6] = [0, 20, 50, 100, 100, 500];
const SNAPSHOT_LOOKS: [u64; 5] = [0, 1000, 2000, 4000, 8000];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Css(String),
    /// The exact accessible name.
    Role {
        role: String,
        name: String,
    },
    /// The exact visible text.
    Text(String),
    /// A reference of an accessibility snapshot of the same frame.
    AriaRef(String),
}

impl Selector {
    fn value(&self) -> Value {
        match self {
            Selector::Css(css) => json!({ "css": css }),
            Selector::Role { role, name } => json!({ "role": role, "name": name }),
            Selector::Text(text) => json!({ "text": text }),
            Selector::AriaRef(reference) => json!({ "ariaRef": reference }),
        }
    }
}

/// Why one attempt did not do what was asked.
pub(super) enum Fault {
    /// The document or element went away meanwhile: look again.
    Gone(String),
    Fatal(Failure),
}

impl Fault {
    pub fn into_failure(self) -> Failure {
        match self {
            Fault::Gone(why) => Failure::failed(why),
            Fault::Fatal(failure) => failure,
        }
    }
}

/// The result object of an evaluation, or what the page's script threw.
pub(super) fn returned(mut answer: Value) -> Result<Value, Fault> {
    if let Some(details) = answer.get("exceptionDetails") {
        let message = details["exception"]["description"]
            .as_str()
            .or_else(|| details["exception"]["value"].as_str())
            .or_else(|| details["text"].as_str())
            .unwrap_or("Evaluation failed");
        return Err(Fault::Fatal(Failure::failed(message)));
    }
    Ok(answer["result"].take())
}

/// Tries until `attempt` has an answer, pausing as `pauses` say.
pub(super) fn retry<T>(
    connection: &Connection,
    limit: Limit<'_>,
    pauses: &[u64],
    mut attempt: impl FnMut() -> Result<Option<T>, Fault>,
) -> Result<T, Failure> {
    let mut gone = String::new();
    for number in 0.. {
        let pause = pauses[number.min(pauses.len() - 1)];
        if let Err(mut failure) = connection.pause(Duration::from_millis(pause), limit) {
            if failure.kind == FailureKind::Timeout && !gone.is_empty() {
                failure.message = format!("{}: {gone}", failure.message);
            }
            return Err(failure);
        }
        match attempt() {
            Ok(Some(answer)) => return Ok(answer),
            Ok(None) => {}
            Err(Fault::Gone(why)) => gone = why,
            Err(Fault::Fatal(failure)) => return Err(failure),
        }
    }
    unreachable!("the range has no end")
}

/// [`retry`] with Playwright's pauses for looking for an element. Short limits look more often.
pub(super) fn backoff<T>(
    connection: &Connection,
    limit: Limit<'_>,
    attempt: impl FnMut() -> Result<Option<T>, Fault>,
) -> Result<T, Failure> {
    let fifth = limit
        .deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        / 5;
    let mut pauses = LOOKS.to_vec();
    while pauses.len() > 1 && pauses.last().is_some_and(|last| u128::from(*last) > fifth) {
        pauses.pop();
    }
    if pauses.len() == 1 {
        pauses.push(20);
    }
    retry(connection, limit, &pauses, attempt)
}

/// One element, in the isolated world of its frame.
pub(super) struct Element {
    pub frame: Frame,
    pub session: String,
    pub context: i64,
    pub object: String,
}

impl Element {
    pub fn connection(&self) -> &Arc<Connection> {
        &self.frame.page.connection
    }

    pub fn command(&self, method: &str, params: Value, limit: Limit<'_>) -> Result<Value, Fault> {
        Ok(self
            .connection()
            .call(&self.session, method, params, limit)?)
    }

    /// Calls a function on the element and gives its value.
    pub fn read(&self, function: &str, arguments: Value, limit: Limit<'_>) -> Result<Value, Fault> {
        let answer = self.command(
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": function,
                "objectId": self.object,
                "arguments": arguments,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true
            }),
            limit,
        )?;
        returned(answer).map(|mut result| result["value"].take())
    }

    /// Calls a method of the page script of the element's frame: `body` sees the script as
    /// `this` and the element as its first argument.
    pub fn script(
        &self,
        body: &str,
        more: &[Value],
        by_value: bool,
        limit: Limit<'_>,
    ) -> Result<Value, Fault> {
        let script = self.frame.script(limit)?;
        if (&script.session, script.context) != (&self.session, self.context) {
            return Err(Fault::Gone("Execution context was destroyed".to_string()));
        }
        let mut arguments = vec![json!({ "objectId": self.object })];
        arguments.extend(more.iter().map(|value| json!({ "value": value })));
        let answer = self.command(
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": body,
                "objectId": script.object,
                "arguments": arguments,
                "returnByValue": by_value,
                "awaitPromise": true,
                "userGesture": true,
                "objectGroup": self.group()
            }),
            limit,
        )?;
        let mut result = returned(answer)?;
        Ok(if by_value {
            result["value"].take()
        } else {
            result
        })
    }

    /// The name under which the objects made for this element are released.
    fn group(&self) -> String {
        format!("ubume-{}", self.object)
    }

    /// The frame a `<iframe>` element shows.
    fn content_frame(&self, limit: Limit<'_>) -> Result<Option<Frame>, Fault> {
        let node = self.command(
            "DOM.describeNode",
            json!({ "objectId": self.object }),
            limit,
        )?;
        Ok(node["node"]["frameId"]
            .as_str()
            .map(|id| self.frame.page.frame(id.to_string())))
    }
}

/// The page script of one frame, loaded in its isolated world.
#[derive(Clone)]
pub(super) struct Script {
    pub session: String,
    pub context: i64,
    pub object: String,
}

/// Elements found together, released together.
pub(super) struct Found {
    pub elements: Vec<Element>,
    connection: Arc<Connection>,
    group: Option<(String, String)>,
}

impl Drop for Found {
    fn drop(&mut self) {
        let Some((session, group)) = self.group.take() else {
            return;
        };
        let mut state = self.connection.lock();
        for element in &self.elements {
            state.tell(
                &session,
                "Runtime.releaseObjectGroup",
                json!({ "objectGroup": element.group() }),
            );
        }
        state.tell(
            &session,
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": group }),
        );
    }
}

impl Frame {
    /// The page script of this frame's current document.
    pub(super) fn script(&self, limit: Limit<'_>) -> Result<Script, Fault> {
        let (session, context) = self.utility(limit)?;
        let kept = {
            let state = self.page.connection.lock();
            state
                .pages
                .get(&self.page.target)
                .and_then(|page| page.frames.get(&self.id))
                .and_then(|frame| frame.script.clone())
        };
        if let Some(((of, id), object)) = kept
            && of == session
            && id == context
        {
            return Ok(Script {
                session,
                context,
                object,
            });
        }
        let options = ubume_json::stringify(&json!({ "frame": self.seq() }));
        let answer = self.page.connection.call(
            &session,
            "Runtime.evaluate",
            json!({ "expression": format!("({PAGE_SCRIPT}\n)({options})"), "contextId": context }),
            limit,
        )?;
        let object = returned(answer)?["objectId"]
            .as_str()
            .ok_or_else(|| Fault::Fatal(Failure::failed("The page script did not load")))?
            .to_string();
        let mut state = self.page.connection.lock();
        if let Some(frame) = state
            .pages
            .get_mut(&self.page.target)
            .and_then(|page| page.frames.get_mut(&self.id))
        {
            frame.script = Some(((session.clone(), context), object.clone()));
        }
        Ok(Script {
            session,
            context,
            object,
        })
    }
}

/// A description of elements, resolved again at each use.
#[derive(Clone)]
pub struct Locator {
    pub(super) frame: Frame,
    selector: Selector,
    nth: Option<usize>,
}

fn several(count: usize) -> Fault {
    Fault::Fatal(Failure::failed(format!(
        "strict mode violation: locator resolved to {count} elements"
    )))
}

impl Locator {
    pub(super) fn new(frame: Frame, selector: Selector) -> Locator {
        Locator {
            frame,
            selector,
            nth: None,
        }
    }

    /// The match at this position, counted from 0.
    pub fn nth(&self, at: usize) -> Locator {
        Locator {
            nth: Some(at),
            ..self.clone()
        }
    }

    /// Every match as things stand.
    pub(super) fn resolve(&self, limit: Limit<'_>) -> Result<Found, Fault> {
        static GROUPS: AtomicU64 = AtomicU64::new(0);
        let group = format!("ubume-query-{}", GROUPS.fetch_add(1, Ordering::Relaxed));
        let script = self.frame.script(limit)?;
        let connection = self.frame.page.connection.clone();
        let mut found = Found {
            elements: Vec::new(),
            connection: connection.clone(),
            group: Some((script.session.clone(), group.clone())),
        };
        let answer = connection.call(
            &script.session,
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": "function(selector) { return this.query(selector, document); }",
                "objectId": script.object,
                "arguments": [{ "value": self.selector.value() }],
                "objectGroup": group
            }),
            limit,
        )?;
        let list = returned(answer)?;
        let Some(list) = list["objectId"].as_str() else {
            return Ok(found);
        };
        let properties = connection.call(
            &script.session,
            "Runtime.getProperties",
            json!({ "objectId": list, "ownProperties": true }),
            limit,
        )?;
        let mut matches: Vec<(usize, String)> = properties["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|property| {
                let at = property["name"].as_str()?.parse().ok()?;
                Some((at, property["value"]["objectId"].as_str()?.to_string()))
            })
            .collect();
        matches.sort_by_key(|(at, _)| *at);
        found.elements = matches
            .into_iter()
            .filter(|(at, _)| self.nth.is_none_or(|nth| nth == *at))
            .map(|(_, object)| Element {
                frame: self.frame.clone(),
                session: script.session.clone(),
                context: script.context,
                object,
            })
            .collect();
        Ok(found)
    }

    /// Does something with the single match, waiting for there to be one. `act` answers
    /// `None` to look again.
    pub(super) fn with<T>(
        &self,
        limit: Limit<'_>,
        checks: bool,
        mut act: impl FnMut(&Element) -> Result<Option<T>, Fault>,
    ) -> Result<T, Failure> {
        backoff(&self.frame.page.connection, limit, || {
            if checks {
                self.frame.page.settled(limit)?;
            }
            let found = self.resolve(limit)?;
            match found.elements.as_slice() {
                [] => Ok(None),
                [element] => act(element),
                several_found => Err(several(several_found.len())),
            }
        })
    }

    pub fn count(&self, limit: Limit<'_>) -> Result<usize, Failure> {
        backoff(&self.frame.page.connection, limit, || {
            Ok(Some(self.resolve(limit)?.elements.len()))
        })
    }

    /// Calls a function with the element and `argument` in the page's own world.
    pub fn evaluate(
        &self,
        function: &str,
        argument: Value,
        limit: Limit<'_>,
    ) -> Result<Value, Failure> {
        let declaration =
            format!("function(argument) {{ return ({function}\n)(this, argument); }}");
        self.with(limit, false, |element| {
            let (session, context) = self.frame.main(limit)?;
            if session != element.session {
                return Err(Fault::Gone("Execution context was destroyed".to_string()));
            }
            let node = element.command(
                "DOM.describeNode",
                json!({ "objectId": element.object }),
                limit,
            )?;
            let own = element.command(
                "DOM.resolveNode",
                json!({
                    "backendNodeId": node["node"]["backendNodeId"],
                    "executionContextId": context,
                    "objectGroup": format!("ubume-{}", element.object)
                }),
                limit,
            )?;
            let answer = element.command(
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": declaration,
                    "objectId": own["object"]["objectId"],
                    "arguments": [{ "value": argument }],
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true
                }),
                limit,
            )?;
            returned(answer).map(|mut result| Some(result["value"].take()))
        })
    }

    /// Calls a function on the element, with `argument`, where the page's scripts cannot have
    /// replaced anything it uses.
    pub fn evaluate_apart(
        &self,
        function: &str,
        argument: Value,
        limit: Limit<'_>,
    ) -> Result<Value, Failure> {
        self.with(limit, false, |element| {
            let arguments = json!([{ "value": argument }]);
            element.read(function, arguments, limit).map(Some)
        })
    }

    pub fn inner_text(&self, limit: Limit<'_>) -> Result<String, Failure> {
        self.with(limit, false, |element| {
            let text = element.read(
                "function() { if (this.nodeType !== 1 || this.namespaceURI !== 'http://www.w3.org/1999/xhtml') throw new Error('Node is not an HTMLElement'); return this.innerText; }",
                json!([]),
                limit,
            )?;
            Ok(Some(text.as_str().unwrap_or("").to_string()))
        })
    }

    pub fn attribute(&self, name: &str, limit: Limit<'_>) -> Result<Option<String>, Failure> {
        self.with(limit, false, |element| {
            let value = element.read(
                "function(name) { if (this.nodeType !== 1) throw new Error('Node is not an Element'); return this.getAttribute(name); }",
                json!([{ "value": name }]),
                limit,
            )?;
            Ok(Some(value.as_str().map(str::to_string)))
        })
    }

    /// The frame whose document holds the element.
    pub fn owner_frame(&self, limit: Limit<'_>) -> Result<Option<Frame>, Failure> {
        self.with(limit, false, |element| {
            let answer = element.command(
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": "function() { const own = this.documentElement && this.documentElement.ownerDocument === this; return own ? this.documentElement : this.ownerDocument ? this.ownerDocument.documentElement : null; }",
                    "objectId": element.object,
                    "objectGroup": format!("ubume-{}", element.object)
                }),
                limit,
            )?;
            let root = returned(answer)?;
            let Some(root) = root["objectId"].as_str() else {
                return Ok(Some(None));
            };
            let node = element.command("DOM.describeNode", json!({ "objectId": root }), limit)?;
            Ok(Some(
                node["node"]["frameId"]
                    .as_str()
                    .map(|id| element.frame.page.frame(id.to_string())),
            ))
        })
    }

    /// The accessibility snapshot of the element, with the frames inside it merged in.
    pub fn aria_snapshot(&self, depth: Option<u32>, limit: Limit<'_>) -> Result<Value, Failure> {
        let body = Selector::Css("body,frameset".to_string());
        snapshot(
            &self.frame.page.connection,
            limit,
            depth.map(i64::from),
            &mut || {
                let found = self.resolve(limit)?;
                match found.elements.len() {
                    0 => Ok(None),
                    1 => Ok(Some(found)),
                    count => Err(several(count)),
                }
            },
            &body,
        )
        .map(Value::Array)
    }
}

/// One frame's snapshot, and that of every frame in it. `root` finds the element to start at.
fn snapshot(
    connection: &Arc<Connection>,
    limit: Limit<'_>,
    depth: Option<i64>,
    root: &mut dyn FnMut() -> Result<Option<Found>, Fault>,
    body: &Selector,
) -> Result<Vec<Value>, Failure> {
    let mut options = json!({ "mode": "ai" });
    if let Some(depth) = depth {
        options["depth"] = json!(depth);
    }
    let (mut own, frame) = retry(connection, limit, &SNAPSHOT_LOOKS, || {
        // Playwright waits for a document to look into, not for a match in it.
        let found = root()?;
        let Some(element) = found.as_ref().and_then(|found| found.elements.first()) else {
            return Err(Fault::Fatal(Failure::failed(
                "Selector does not match any element",
            )));
        };
        let taken = element.script(
            "function(node, options) { return this.ariaSnapshotJSON(node, options); }",
            std::slice::from_ref(&options),
            true,
            limit,
        )?;
        Ok(Some((taken, element.frame.clone())))
    })?;

    let mut children: Vec<(String, Vec<Value>)> = Vec::new();
    for reference in own["iframeRefs"].as_array().into_iter().flatten() {
        let Some(reference) = reference.as_str() else {
            continue;
        };
        let Some(at) = own["iframeDepths"][reference].as_i64() else {
            continue;
        };
        let inner = depth
            .filter(|depth| *depth != 0)
            .map(|depth| depth - at - 1);
        let holder = frame.locator(Selector::AriaRef(reference.to_string()));
        let child = snapshot(
            connection,
            limit,
            inner,
            &mut || {
                let found = holder.resolve(limit)?;
                let child = match found.elements.first() {
                    Some(element) => element.content_frame(limit)?,
                    None => None,
                };
                child
                    .map(|child| child.locator(body.clone()).resolve(limit))
                    .transpose()
            },
            body,
        );
        match child {
            Ok(child) => children.push((reference.to_string(), child)),
            Err(failure) if failure.kind == FailureKind::Failed => {}
            Err(failure) => return Err(failure),
        }
    }

    let mut json = match own["json"].take() {
        Value::Array(json) => json,
        _ => Vec::new(),
    };
    json.iter_mut().for_each(|node| merge(node, &mut children));
    Ok(json)
}

/// Puts each frame's snapshot under the node of its `<iframe>`.
fn merge(node: &mut Value, children: &mut Vec<(String, Vec<Value>)>) {
    if !node.is_object() {
        return;
    }
    if node["role"] == json!("iframe")
        && let Some(reference) = node["ref"].as_str()
    {
        if let Some(at) = children.iter().position(|(of, _)| of == reference) {
            let (_, child) = children.swap_remove(at);
            if !child.is_empty() {
                node["children"] = Value::Array(child);
            }
        }
        return;
    }
    if let Some(Value::Array(below)) = node.get_mut("children") {
        below.iter_mut().for_each(|node| merge(node, children));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_snapshot_goes_under_its_iframe() {
        let mut node = json!({ "role": "generic", "children": [
            "text", { "role": "iframe", "ref": "e2" }, { "role": "iframe", "ref": "e3" } ] });
        let mut children = vec![("e2".to_string(), vec![json!("inside")])];
        merge(&mut node, &mut children);
        assert_eq!(node["children"][1]["children"], json!(["inside"]));
        assert_eq!(
            node["children"][2],
            json!({ "role": "iframe", "ref": "e3" })
        );
    }
}
