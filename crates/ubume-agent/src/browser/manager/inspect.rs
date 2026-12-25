//! What a page shows, in bounded form. Private and form fields never show their values.

use std::time::Duration;

use ubume_core::CancelToken;
use ubume_core::computer_use::browser::tools::safe_browser_url;
use ubume_json::{Object, Value, json, stringify};
use ubume_text::js;

use super::super::engine::{Frame, Locator, Selector};
use super::{
    DEFAULT_TIME, Error, Manager, Session, check, link_address, lock, string, truthy, within,
};

const MAX_ELEMENTS: usize = 100;
const MAX_TEXT: usize = 8000;
const MAX_RESULT_BYTES: usize = 32_768;
const MAX_FRAMES: usize = 16;
const DEPTH: u32 = 8;
const LOOK: Duration = Duration::from_secs(10);

/// What an element reference stands for.
#[derive(Clone)]
pub(super) struct Ref {
    pub frame: Frame,
    /// The reference in the frame's snapshot.
    pub native: String,
    pub epoch: u64,
    role: String,
    name: String,
}

struct Walk<'a> {
    session: &'a Session,
    cancel: &'a CancelToken,
    url: String,
    refs: Vec<(String, Ref)>,
    elements: Vec<Value>,
    texts: Vec<String>,
    text_size: usize,
    truncated: bool,
}

impl Walk<'_> {
    fn full(&self) -> bool {
        self.elements.len() >= MAX_ELEMENTS || self.text_size >= MAX_TEXT
    }

    fn visit_text(&mut self, text: &str, depth: u32) {
        if depth > DEPTH || self.full() {
            self.truncated = true;
            return;
        }
        let text = self.session.scrub(text);
        let room = i64::try_from(MAX_TEXT - self.text_size).unwrap_or(i64::MAX);
        // A cut through an emoji loses its half here, but counts as in the reference.
        self.text_size += js::utf16_len(&text).min(MAX_TEXT - self.text_size);
        let text = js::slice(&text, 0, room);
        self.texts.push(text.to_string());
    }

    /// Whether the element is a form field, and then its label. Unknown counts as private.
    fn field(&self, frame: &Frame, native: &str) -> (bool, String) {
        let element: Locator = frame.locator(Selector::AriaRef(native.to_string()));
        let private = element
            .evaluate(
                "(el) => el.matches(\"input,textarea,select,[contenteditable]\")",
                Value::Null,
                within(self.cancel, LOOK),
            )
            .map_or(true, |matches| truthy(Some(&matches)));
        if !private {
            return (false, String::new());
        }
        let label = element
            .evaluate(
                "(el) => el.getAttribute(\"aria-label\") || [...(el.labels ?? [])].map((label) => label.textContent).join(\" \")",
                Value::Null,
                within(self.cancel, LOOK),
            )
            .ok()
            .and_then(|label| label.as_str().map(str::to_string))
            .unwrap_or_default();
        (true, label)
    }

    fn visit(&mut self, frame: &Frame, node: &Value, depth: u32) {
        if depth > DEPTH || self.full() {
            self.truncated = true;
            return;
        }
        if let Some(text) = node.as_str() {
            self.visit_text(text, depth);
            return;
        }
        let Some(item) = node.as_object() else {
            return;
        };
        let native = item.get("ref").and_then(Value::as_str);
        let (private, label) = native.map_or_else(
            || (false, String::new()),
            |native| self.field(frame, native),
        );
        let found_role = item.get("role").filter(|role| !role.is_null());
        let role = if private && found_role.and_then(Value::as_str) == Some("generic") {
            "textbox".to_string()
        } else {
            found_role.map_or_else(|| "text".to_string(), |role| string(Some(role)))
        };
        let name = if label.is_empty() {
            let name = item.get("name").filter(|name| !name.is_null());
            name.map_or_else(String::new, |name| string(Some(name)))
        } else {
            label
        };
        let text = item.get("text").and_then(Value::as_str);
        let pointer = item.get("cursor").and_then(Value::as_str) == Some("pointer");
        if (role != "generic" || pointer) && role != "text" && role != "iframe" {
            let mut entry = Object::new();
            entry.insert("role".into(), Value::from(role.as_str()));
            entry.insert(
                "name".into(),
                Value::from(js::slice(&self.session.scrub(&name), 0, 240)),
            );
            if let Some(native) = native {
                let id = self.reference(frame, native, &role, &name);
                entry.insert("element".into(), Value::from(id));
            }
            for key in ["checked", "disabled", "expanded", "selected", "level"] {
                if let Some(value) = item.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            if let Some(url) = item.get("url").and_then(Value::as_str)
                && let Some(url) = link_address(&self.url, url)
            {
                entry.insert("url".into(), Value::from(self.session.scrub(&url)));
            }
            if !private && let Some(text) = text {
                let text = self.session.scrub(text);
                entry.insert("text".into(), Value::from(js::slice(&text, 0, 500)));
            }
            self.elements.push(Value::Object(entry));
        }
        if !private && role != "iframe" {
            if let Some(text) = text {
                self.visit_text(text, depth + 1);
            }
            for child in item
                .get("children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                self.visit(frame, child, depth + 1);
            }
        }
    }

    /// The same reference for an element already seen in this epoch, else the next one.
    fn reference(&mut self, frame: &Frame, native: &str, role: &str, name: &str) -> String {
        let mut state = lock(&self.session.state);
        let epoch = state.epoch;
        let known = state.refs.iter().find(|(_, known)| {
            known.frame == *frame
                && known.native == native
                && known.epoch == epoch
                && known.role == role
                && known.name == name
        });
        let id = match known {
            Some((id, _)) => id.clone(),
            None => {
                state.next_ref += 1;
                format!("e{}", state.next_ref)
            }
        };
        drop(state);
        let reference = Ref {
            frame: frame.clone(),
            native: native.to_string(),
            epoch,
            role: role.to_string(),
            name: name.to_string(),
        };
        match self.refs.iter_mut().find(|(of, _)| *of == id) {
            Some((_, old)) => *old = reference,
            None => self.refs.push((id.clone(), reference)),
        }
        id
    }
}

impl Manager {
    /// The page's elements and visible text; with `scope`, only that part of it.
    pub(super) fn inspect(
        &self,
        session: &Session,
        cancel: &CancelToken,
        scope: Option<&Locator>,
    ) -> Result<Value, Error> {
        let page = session.current()?;
        let refs = match scope {
            Some(_) => {
                let state = lock(&session.state);
                let from = state.refs.len().saturating_sub(MAX_ELEMENTS);
                state.refs[from..].to_vec()
            }
            None => Vec::new(),
        };
        let mut walk = Walk {
            session,
            cancel,
            url: page.url(),
            refs,
            elements: Vec::new(),
            texts: Vec::new(),
            text_size: 0,
            truncated: false,
        };
        let frames = match scope {
            Some(scope) => {
                let owner = scope.owner_frame(within(cancel, LOOK))?;
                vec![owner.unwrap_or_else(|| page.main_frame())]
            }
            None => {
                let mut frames = page.frames();
                frames.truncate(MAX_FRAMES);
                frames
            }
        };
        for frame in frames {
            if frame.is_detached() {
                continue;
            }
            let body;
            let root = match scope {
                Some(scope) => scope,
                None => {
                    body = frame.locator(Selector::Css("body".to_string()));
                    &body
                }
            };
            let snapshot = root.aria_snapshot(Some(DEPTH), within(cancel, LOOK))?;
            walk.url = page.url();
            for node in snapshot.as_array().into_iter().flatten() {
                walk.visit(&frame, node, 0);
            }
            if scope.is_some() || walk.full() {
                break;
            }
        }
        let Walk {
            refs,
            mut elements,
            texts,
            mut truncated,
            ..
        } = walk;
        lock(&session.state).refs = refs;
        check(cancel)?;
        let ready = page.main_frame().evaluate(
            "() => document.readyState",
            Value::Null,
            within(cancel, DEFAULT_TIME),
        )?;
        let ready = ready
            .as_str()
            .filter(|state| ["loading", "interactive", "complete"].contains(state))
            .unwrap_or("unknown");
        let url = session.scrub(&safe_browser_url(&page.url()));
        let title = session.scrub(&page.title(within(cancel, DEFAULT_TIME))?);
        let mut text = texts.join("\n");
        let note = if truncated {
            " (truncated; inspect a section for more)"
        } else {
            ""
        };
        let summary = format!("Page inspected: {} elements{note}.", elements.len());
        let shown = json!({
            "url": js::slice(&url, 0, 2048),
            "title": js::slice(&title, 0, 500),
            "loadState": ready,
        });
        let result = |elements: &[Value], text: &str, truncated: bool| {
            json!({
                "summary": summary,
                "page": shown,
                "elements": elements,
                "visibleText": text,
                "truncated": truncated,
            })
        };
        // The serialized size is bounded: elements go first, then text.
        while stringify(&result(&elements, &text, truncated)).len() > MAX_RESULT_BYTES
            && elements.pop().is_some()
        {
            truncated = true;
        }
        if stringify(&result(&elements, &text, truncated)).len() > MAX_RESULT_BYTES {
            text = js::slice(&text, 0, (MAX_RESULT_BYTES - 1024) as i64).to_string();
            truncated = true;
        }
        Ok(result(&elements, &text, truncated))
    }
}
