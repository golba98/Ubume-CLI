//! What is known about each page's frames, and the events of a page or frame session that
//! change it: attaching, navigating, lifecycle, script worlds, dialogs and crashes.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ubume_json::{Value, json};

use super::connection::{Effect, Kind, State};
use super::page::Page;
use super::{ContextOptions, PageEvent};

/// The name of the isolated world the page script runs in.
pub(super) const WORLD: &str = "__ubume_utility__";

/// How long a frame has to be without requests to count as idle.
pub(super) const NETWORK_IDLE: Duration = Duration::from_millis(500);

/// How many new documents one waiting call keeps. The one it wants is among the first.
const REMEMBERED: usize = 16;

pub(super) struct ContextState {
    pub options: std::sync::Arc<ContextOptions>,
}

/// A navigation that happened or was given up.
#[derive(Clone)]
pub(super) struct Navigation {
    pub number: u64,
    pub new_document: bool,
    pub document: Option<String>,
    pub error: Option<String>,
}

/// What the main frame did since a call began to wait. Only the first navigation within the
/// document is kept, so a page that makes many crowds nothing out.
#[derive(Default)]
pub(super) struct Watch {
    new_documents: Vec<Navigation>,
    same_document: Option<Navigation>,
}

impl Watch {
    fn see(&mut self, navigation: Navigation) {
        if !navigation.new_document {
            self.same_document.get_or_insert(navigation);
        } else if self.new_documents.len() < REMEMBERED {
            self.new_documents.push(navigation);
        }
    }

    /// The earliest navigation that `wanted` accepts.
    pub fn first(&self, wanted: impl Fn(&Navigation) -> bool) -> Option<&Navigation> {
        self.new_documents
            .iter()
            .chain(&self.same_document)
            .filter(|navigation| wanted(navigation))
            .min_by_key(|navigation| navigation.number)
    }
}

#[derive(Default)]
pub(super) struct FrameState {
    pub parent: Option<String>,
    pub children: Vec<String>,
    pub url: String,
    /// The number in the frame's element references.
    pub seq: u32,
    /// The session of a frame that runs in a process of its own.
    pub session: Option<String>,
    pub swapped: bool,
    pub loaded: bool,
    pub parsed: bool,
    pub network_idle: bool,
    /// The frame itself was without requests long enough.
    quiet: bool,
    /// The document being loaded; `Some(None)` before it has a name.
    pub pending: Option<Option<String>>,
    pub navigation_count: u64,
    /// The navigation count when the frame last asked for a navigation.
    pub asked_at: Option<u64>,
    /// How often it has asked.
    pub asked: u64,
    /// The session and context of the isolated world.
    pub utility: Option<(String, i64)>,
    pub main: Option<(String, i64)>,
    /// The page script's object, and the context it lives in.
    pub script: Option<((String, i64), String)>,
    pub requests: usize,
    pub idle_since: Option<Instant>,
}

impl FrameState {
    fn new(parent: Option<String>, seq: u32) -> FrameState {
        // Playwright starts a frame's idle timer when it makes the frame.
        FrameState {
            parent,
            seq,
            idle_since: Some(Instant::now()),
            ..FrameState::default()
        }
    }

    /// As Playwright: a frame that already counts as idle does not start again.
    fn start_timer(&mut self) {
        if !self.network_idle {
            self.idle_since = Some(Instant::now());
        }
    }

    fn stop_timer(&mut self) {
        self.idle_since = None;
        self.quiet = false;
    }
}

pub(super) struct PageState {
    pub context: String,
    pub session: String,
    pub frames: HashMap<String, FrameState>,
    pub main: String,
    next_seq: u32,
    pub ready: bool,
    pub set_up: bool,
    pub committed: bool,
    pub failed: Option<String>,
    pub closed: bool,
    pub crashed: bool,
    pub width: u32,
    pub height: u32,
    /// Requests under way, by their id, with the frame that made each.
    pub inflight: HashMap<String, String>,
    /// Requests that load a document, by their id.
    pub documents: HashMap<String, String>,
    /// The calls that wait for a navigation of the main frame.
    pub watchers: HashMap<u64, Watch>,
    last_watch: u64,
}

impl PageState {
    pub fn new(context: &str, session: &str, target: &str, width: u32, height: u32) -> PageState {
        let mut frames = HashMap::new();
        frames.insert(target.to_string(), FrameState::new(None, 0));
        PageState {
            context: context.to_string(),
            session: session.to_string(),
            frames,
            main: target.to_string(),
            next_seq: 1,
            ready: false,
            set_up: false,
            committed: false,
            failed: None,
            closed: false,
            crashed: false,
            width,
            height,
            inflight: HashMap::new(),
            documents: HashMap::new(),
            watchers: HashMap::new(),
            last_watch: 0,
        }
    }

    /// Starts to keep the main frame's navigations for a call.
    pub fn watch(&mut self) -> u64 {
        self.last_watch += 1;
        self.watchers.insert(self.last_watch, Watch::default());
        self.last_watch
    }

    fn navigated(
        &mut self,
        frame: &str,
        new_document: bool,
        document: Option<String>,
        error: Option<String>,
    ) {
        let Some(found) = self.frames.get_mut(frame) else {
            return;
        };
        found.navigation_count += 1;
        if frame != self.main {
            return;
        }
        let navigation = Navigation {
            number: found.navigation_count,
            new_document,
            document,
            error,
        };
        for watch in self.watchers.values_mut() {
            watch.see(navigation.clone());
        }
    }

    /// The session that runs a frame: its own, or that of the nearest frame above it.
    pub fn session_of(&self, frame: &str) -> Option<&str> {
        let mut at = frame;
        loop {
            if at == self.main {
                return Some(&self.session);
            }
            let found = self.frames.get(at)?;
            if let Some(session) = &found.session {
                return Some(session);
            }
            at = found.parent.as_deref()?;
        }
    }

    /// Whether an event about `frame` from `session` is one of a session that no longer runs it.
    fn stale(&self, frame: &str, session: &str) -> bool {
        let Some(found) = self.frames.get(frame) else {
            return true;
        };
        match self.session_of(frame) {
            Some(running) => running != session && !found.swapped,
            None => true,
        }
    }

    /// The frames in the order of Playwright's `page.frames()`.
    pub fn frame_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        self.collect(&self.main, &mut ids);
        ids
    }

    fn collect(&self, frame: &str, ids: &mut Vec<String>) {
        if let Some(found) = self.frames.get(frame) {
            ids.push(frame.to_string());
            for child in &found.children {
                self.collect(child, ids);
            }
        }
    }

    pub fn attach(&mut self, frame: &str, parent: Option<&str>) {
        let Some(parent) = parent else {
            // The main frame keeps its state under a new name.
            if self.main != frame
                && let Some(main) = self.frames.remove(&self.main)
            {
                for child in &main.children {
                    if let Some(child) = self.frames.get_mut(child) {
                        child.parent = Some(frame.to_string());
                    }
                }
                self.frames.insert(frame.to_string(), main);
                self.main = frame.to_string();
            }
            return;
        };
        if self.frames.contains_key(frame) {
            return;
        }
        let Some(above) = self.frames.get_mut(parent) else {
            return;
        };
        above.children.push(frame.to_string());
        let seq = self.next_seq;
        self.next_seq += 1;
        self.frames.insert(
            frame.to_string(),
            FrameState::new(Some(parent.to_string()), seq),
        );
    }

    pub fn remove_children(&mut self, frame: &str) {
        let children = self
            .frames
            .get_mut(frame)
            .map(|found| std::mem::take(&mut found.children))
            .unwrap_or_default();
        for child in children {
            self.remove_children(&child);
            self.frames.remove(&child);
        }
    }

    pub fn detach(&mut self, frame: &str) {
        self.update_idle(Instant::now());
        let Some(parent) = self
            .frames
            .get(frame)
            .and_then(|found| found.parent.clone())
        else {
            return;
        };
        self.remove_children(frame);
        self.frames.remove(frame);
        if let Some(parent) = self.frames.get_mut(&parent) {
            parent.children.retain(|child| child != frame);
        }
        self.recalculate_idle();
    }

    /// A new document was committed in a frame.
    fn commit(&mut self, frame: &str, url: String, document: String, initial: bool) {
        self.update_idle(Instant::now());
        self.remove_children(frame);
        let main = self.main == frame;
        let next = self.next_seq;
        // Requests of the old document no longer count.
        self.inflight
            .retain(|request, of| of != frame || *request == document);
        let requests = self.inflight.values().filter(|of| *of == frame).count();
        let Some(found) = self.frames.get_mut(frame) else {
            return;
        };
        let previous = std::mem::replace(&mut found.url, url);
        let mut keep = None;
        if let Some(pending) = found.pending.take()
            && pending.as_ref().is_some_and(|pending| *pending != document)
        {
            keep = Some(pending);
        }
        found.loaded = false;
        found.parsed = false;
        found.network_idle = false;
        found.requests = requests;
        found.stop_timer();
        if requests == 0 {
            found.start_timer();
        }
        found.pending = keep;
        if !initial && main && !previous.is_empty() && previous != "about:blank" {
            found.seq = next;
            self.next_seq += 1;
        }
        self.navigated(frame, true, Some(document), None);
        self.recalculate_idle();
    }

    pub fn abort_navigation(&mut self, frame: &str, error: &str, document: Option<&str>) {
        let Some(found) = self.frames.get_mut(frame) else {
            return;
        };
        let Some(pending) = found.pending.clone() else {
            return;
        };
        if let Some(document) = document
            && pending.as_deref() != Some(document)
        {
            return;
        }
        found.pending = None;
        self.navigated(frame, true, pending, Some(error.to_string()));
    }

    /// Runs the idle timers that are due.
    pub fn update_idle(&mut self, now: Instant) {
        let mut due = false;
        for found in self.frames.values_mut() {
            if found
                .idle_since
                .is_some_and(|since| now.duration_since(since) >= NETWORK_IDLE)
            {
                found.idle_since = None;
                found.quiet = true;
                due = true;
            }
        }
        if due {
            self.recalculate_idle();
        }
    }

    /// A frame counts as idle while it is quiet and every frame in it counts as idle, so a
    /// parent loses it again when a child does not have it.
    pub fn recalculate_idle(&mut self) {
        for id in self.frame_ids().iter().rev() {
            let Some(found) = self.frames.get(id) else {
                continue;
            };
            let idle = found.quiet
                && found.children.iter().all(|child| {
                    self.frames
                        .get(child)
                        .is_some_and(|child| child.network_idle)
                });
            if let Some(found) = self.frames.get_mut(id) {
                found.network_idle = idle;
            }
        }
    }

    pub fn request_started(&mut self, request: &str, frame: &str) {
        self.update_idle(Instant::now());
        if self.inflight.contains_key(request) {
            return;
        }
        let Some(found) = self.frames.get_mut(frame) else {
            return;
        };
        self.inflight.insert(request.to_string(), frame.to_string());
        found.requests += 1;
        if found.requests == 1 {
            found.stop_timer();
        }
    }

    pub fn request_ended(&mut self, request: &str) {
        self.update_idle(Instant::now());
        if let Some(frame) = self.inflight.remove(request)
            && let Some(found) = self.frames.get_mut(&frame)
        {
            found.requests = found.requests.saturating_sub(1);
            if found.requests == 0 {
                found.start_timer();
            }
        }
    }
}

impl State {
    /// The target of the page a session belongs to.
    pub fn page_of(&self, session: &str) -> Option<String> {
        self.sessions.get(session)?.page.clone()
    }

    fn emit(
        &self,
        target: &str,
        event: fn(Page) -> PageEvent,
        page: Option<Page>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(found) = self.pages.get(target) else {
            return;
        };
        if let (Some(context), Some(page)) = (self.contexts.get(&found.context), page) {
            effects.push(Effect::Emit(context.options.events.clone(), event(page)));
        }
    }

    pub fn page_handle(&self, target: &str) -> Option<Page> {
        self.pages.get(target)?;
        let connection = self.this.upgrade()?;
        Some(Page::new(connection, target))
    }

    /// Reports a page once it is set up and shows a document.
    pub fn report_ready(&mut self, target: &str, effects: &mut Vec<Effect>) {
        let Some(found) = self.pages.get_mut(target) else {
            return;
        };
        if found.ready
            || !found.set_up
            || !found.committed
            || found.failed.is_some()
            || found.closed
        {
            return;
        }
        found.ready = true;
        self.emit(target, PageEvent::Opened, self.page_handle(target), effects);
    }

    pub fn page_closed(&mut self, target: &str, effects: &mut Vec<Effect>) {
        let Some(found) = self.pages.get_mut(target) else {
            return;
        };
        if found.closed {
            return;
        }
        found.closed = true;
        found.frames.clear();
        let ready = found.ready;
        self.page_order.retain(|other| other != target);
        if ready {
            self.emit(target, PageEvent::Closed, self.page_handle(target), effects);
        }
    }

    /// Reports a navigation of any frame, once the page itself has been reported.
    fn navigated(&self, target: &str, effects: &mut Vec<Effect>) {
        if self.pages.get(target).is_some_and(|found| found.ready) {
            self.emit(
                target,
                PageEvent::Navigated,
                self.page_handle(target),
                effects,
            );
        }
    }

    pub fn page_event(
        &mut self,
        session: &str,
        method: &str,
        params: &Value,
        effects: &mut Vec<Effect>,
    ) {
        let Some(target) = self.page_of(session) else {
            return;
        };
        let main_session = self
            .sessions
            .get(session)
            .is_some_and(|found| found.kind == Kind::Page);
        let lifecycle = self
            .sessions
            .get(session)
            .is_some_and(|found| found.lifecycle);
        let text = |name: &str| params[name].as_str().unwrap_or("").to_string();
        match method {
            "Inspector.targetCrashed" => {
                if let Some(found) = self.sessions.get_mut(session) {
                    found.crashed = true;
                }
                self.fail_session(session, "Page crashed", effects);
                // As Playwright, a frame's own process takes the page with it.
                let frame_session = self
                    .sessions
                    .get(session)
                    .is_some_and(|found| found.kind != Kind::Worker);
                if frame_session && let Some(page) = self.pages.get_mut(&target) {
                    page.crashed = true;
                    if page.ready {
                        self.emit(
                            &target,
                            PageEvent::Crashed,
                            self.page_handle(&target),
                            effects,
                        );
                    } else {
                        page.failed = Some("Page crashed".to_string());
                    }
                }
                return;
            }
            "Page.javascriptDialogOpening" => {
                self.tell(
                    session,
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": false }),
                );
                if main_session
                    && params["type"] == json!("beforeunload")
                    && let Some(page) = self.pages.get_mut(&target)
                {
                    let main = page.main.clone();
                    page.abort_navigation(
                        &main,
                        "navigation cancelled by beforeunload dialog",
                        None,
                    );
                }
                return;
            }
            "Page.windowOpen" => {
                let features = params["windowFeatures"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|feature| feature.as_str().map(str::to_string))
                    .collect();
                self.window_features
                    .entry(target)
                    .or_default()
                    .push_back(features);
                return;
            }
            _ => {}
        }
        // A frame that runs elsewhere has its own session here; a new document of that session
        // is not news about the frame it was.
        let has_session = params["frameId"].as_str().is_some_and(|frame| {
            self.sessions
                .values()
                .any(|other| other.kind == Kind::Frame && other.target == frame)
        });
        let Some(page) = self.pages.get_mut(&target) else {
            return;
        };
        match method {
            "Page.frameAttached" => {
                let frame = text("frameId");
                let own = page
                    .frames
                    .get(&frame)
                    .is_some_and(|found| found.session.is_some());
                if has_session && own {
                    if let Some(found) = page.frames.get_mut(&frame) {
                        found.swapped = true;
                    }
                    page.remove_children(&frame);
                } else {
                    page.attach(&frame, params["parentFrameId"].as_str());
                }
            }
            "Page.frameDetached" => {
                let frame = text("frameId");
                if has_session {
                } else if params["reason"] == json!("swap") {
                    page.remove_children(&frame);
                } else {
                    page.detach(&frame);
                }
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                let id = frame["id"].as_str().unwrap_or("").to_string();
                if page.stale(&id, session) {
                    return;
                }
                let url = format!(
                    "{}{}",
                    frame["url"].as_str().unwrap_or(""),
                    frame["urlFragment"].as_str().unwrap_or("")
                );
                let document = frame["loaderId"].as_str().unwrap_or("").to_string();
                page.commit(&id, url, document, false);
                if id == page.main {
                    page.committed = true;
                }
                self.navigated(&target, effects);
                self.report_ready(&target, effects);
            }
            "Page.navigatedWithinDocument" => {
                let frame = text("frameId");
                if page.stale(&frame, session) {
                    return;
                }
                let Some(found) = page.frames.get_mut(&frame) else {
                    return;
                };
                if found.pending == Some(None) {
                    found.pending = None;
                }
                found.url = text("url");
                page.navigated(&frame, false, None, None);
                self.navigated(&target, effects);
            }
            "Page.frameRequestedNavigation" => {
                let frame = text("frameId");
                if page.stale(&frame, session) || params["disposition"] != json!("currentTab") {
                    return;
                }
                if let Some(found) = page.frames.get_mut(&frame) {
                    found.asked_at = Some(found.navigation_count);
                    found.asked += 1;
                    found.pending.get_or_insert(None);
                }
            }
            "Page.lifecycleEvent" => {
                let frame = text("frameId");
                if !lifecycle || page.stale(&frame, session) {
                    return;
                }
                page.update_idle(Instant::now());
                if let Some(found) = page.frames.get_mut(&frame) {
                    let first = match params["name"].as_str() {
                        Some("load") => !std::mem::replace(&mut found.loaded, true),
                        Some("DOMContentLoaded") => !std::mem::replace(&mut found.parsed, true),
                        _ => false,
                    };
                    if first {
                        page.recalculate_idle();
                    }
                }
            }
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                let frame = context["auxData"]["frameId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if page.stale(&frame, session) {
                    return;
                }
                let Some(id) = context["id"].as_i64() else {
                    return;
                };
                let Some(found) = page.frames.get_mut(&frame) else {
                    return;
                };
                if context["auxData"]["isDefault"] == json!(true) {
                    found.main = Some((session.to_string(), id));
                } else if context["name"] == json!(WORLD) {
                    found.utility = Some((session.to_string(), id));
                }
            }
            "Runtime.executionContextDestroyed" => {
                let gone = params["executionContextId"].as_i64();
                forget_contexts(page, |of, id| of == session && Some(id) == gone);
            }
            "Runtime.executionContextsCleared" => forget_contexts(page, |of, _| of == session),
            _ => {}
        }
    }

    /// Takes in the frames a session already has, when its setup asks for them.
    pub fn frame_tree(&mut self, target: &str, session: &str, tree: &Value) {
        let Some(page) = self.pages.get_mut(target) else {
            return;
        };
        let frame = &tree["frame"];
        let id = frame["id"].as_str().unwrap_or("").to_string();
        page.attach(&id, frame["parentId"].as_str());
        if !page.stale(&id, session) {
            let url = format!(
                "{}{}",
                frame["url"].as_str().unwrap_or(""),
                frame["urlFragment"].as_str().unwrap_or("")
            );
            let document = frame["loaderId"].as_str().unwrap_or("").to_string();
            page.commit(&id, url, document, true);
        }
        for child in tree["childFrames"].as_array().into_iter().flatten() {
            self.frame_tree(target, session, child);
        }
    }
}

pub(super) fn forget_contexts(page: &mut PageState, gone: impl Fn(&str, i64) -> bool) {
    for frame in page.frames.values_mut() {
        if frame.main.as_ref().is_some_and(|(of, id)| gone(of, *id)) {
            frame.main = None;
        }
        if frame.utility.as_ref().is_some_and(|(of, id)| gone(of, *id)) {
            frame.utility = None;
            frame.script = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigations_within_a_document_do_not_crowd_out_the_one_waited_for() {
        let mut page = PageState::new("context", "session", "main", 1, 1);
        let watch = page.watch();
        page.navigated("main", true, Some("wanted".to_string()), None);
        for _ in 0..1000 {
            page.navigated("main", false, None, None);
        }
        let seen = &page.watchers[&watch];
        let found = seen.first(|navigation| navigation.new_document);
        assert_eq!(
            found.and_then(|found| found.document.as_deref()),
            Some("wanted")
        );
        assert_eq!(seen.new_documents.len(), 1);
        assert_eq!(
            seen.first(|found| !found.new_document).map(|f| f.number),
            Some(2)
        );
    }
}
