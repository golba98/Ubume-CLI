//! Pages and frames: navigating and waiting for it, and reading from their documents.

use std::sync::Arc;

use ubume_json::{Value, json};

use super::connection::{Connection, State};
use super::frames::{FrameState, Navigation, PageState};
use super::locator::{Fault, Locator, Selector, backoff};
use super::{Failure, FailureKind, Limit, keys};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    DomContentLoaded,
    Load,
    NetworkIdle,
}

/// A page: a handle that stays valid, and says so when the page is gone.
#[derive(Clone)]
pub struct Page {
    pub(super) connection: Arc<Connection>,
    pub(super) target: String,
}

impl PartialEq for Page {
    fn eq(&self, other: &Page) -> bool {
        Arc::ptr_eq(&self.connection, &other.connection) && self.target == other.target
    }
}

/// A frame of a page.
#[derive(Clone, PartialEq)]
pub struct Frame {
    pub(super) page: Page,
    pub(super) id: String,
}

fn closed() -> Failure {
    Failure::closed("Target page has been closed")
}

/// The page, while it can still be spoken to.
pub(super) fn live<'a>(state: &'a State, target: &str) -> Result<&'a PageState, Failure> {
    match state.pages.get(target) {
        Some(page) if page.crashed => Err(Failure::closed("Page crashed")),
        Some(page) if !page.closed => Ok(page),
        _ => Err(closed()),
    }
}

/// A call's place among the page's watchers, given up when the call ends.
struct Watching<'a> {
    page: &'a Page,
    frame: String,
    id: u64,
}

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        let mut state = self.page.connection.lock();
        if let Some(page) = state.pages.get_mut(&self.page.target) {
            page.watchers.remove(&self.id);
        }
    }
}

impl Page {
    pub(super) fn new(connection: Arc<Connection>, target: &str) -> Page {
        Page {
            connection,
            target: target.to_string(),
        }
    }

    pub fn is_closed(&self) -> bool {
        live(&self.connection.lock(), &self.target)
            .is_err_and(|failure| failure.message != "Page crashed")
    }

    pub fn url(&self) -> String {
        let state = self.connection.lock();
        state
            .pages
            .get(&self.target)
            .and_then(|page| page.frames.get(&page.main))
            .map_or_else(String::new, |frame| frame.url.clone())
    }

    pub fn main_frame(&self) -> Frame {
        let id = self
            .connection
            .lock()
            .pages
            .get(&self.target)
            .map_or_else(|| self.target.clone(), |page| page.main.clone());
        self.frame(id)
    }

    pub fn frames(&self) -> Vec<Frame> {
        let ids = self
            .connection
            .lock()
            .pages
            .get(&self.target)
            .map_or_else(Vec::new, |page| {
                // In the order they attached, as Playwright's client lists them.
                let mut ids = page.frame_ids();
                ids.sort_by_key(|id| page.frames.get(id).map(|frame| frame.seq));
                ids
            });
        ids.into_iter().map(|id| self.frame(id)).collect()
    }

    pub(super) fn frame(&self, id: String) -> Frame {
        Frame {
            page: self.clone(),
            id,
        }
    }

    pub(super) fn session(&self) -> Result<String, Failure> {
        Ok(live(&self.connection.lock(), &self.target)?.session.clone())
    }

    /// Sends a command to the page's session and waits for the answer.
    pub(super) fn call(
        &self,
        method: &str,
        params: Value,
        limit: Limit<'_>,
    ) -> Result<Value, Failure> {
        let session = self.session()?;
        self.connection.call(&session, method, params, limit)
    }

    pub fn title(&self, limit: Limit<'_>) -> Result<String, Failure> {
        let frame = self.main_frame();
        backoff(&self.connection, limit, || {
            let (session, context) = frame.utility(limit)?;
            let answer = self
                .connection
                .call(
                    &session,
                    "Runtime.evaluate",
                    json!({ "expression": "document.title", "contextId": context, "returnByValue": true }),
                    limit,
                )
                .map_err(Fault::from)?;
            Ok(Some(
                answer["result"]["value"].as_str().unwrap_or("").to_string(),
            ))
        })
    }

    /// Starts to keep the main frame's navigations. Called before the command that causes
    /// one, so that none is missed.
    fn watch(&self) -> Result<Watching<'_>, Failure> {
        let mut state = self.connection.lock();
        live(&state, &self.target)?;
        let page = state.pages.get_mut(&self.target).ok_or_else(closed)?;
        Ok(Watching {
            page: self,
            frame: page.main.clone(),
            id: page.watch(),
        })
    }

    /// Waits for a navigation since `watching` began that `wanted` accepts, and
    /// gives its failure as the answer when it has one.
    fn navigation(
        &self,
        watching: &Watching<'_>,
        what: &str,
        limit: Limit<'_>,
        wanted: impl Fn(&Navigation) -> bool,
    ) -> Result<Navigation, Failure> {
        self.connection.wait(limit, |state| {
            let page = match live(state, &self.target) {
                Ok(page) => page,
                Err(failure) => return Some(Err(failure)),
            };
            let found = page.watchers.get(&watching.id)?.first(&wanted)?;
            Some(match &found.error {
                Some(error) => Err(Failure::failed(format!("{what}: {error}"))),
                None => Ok(found.clone()),
            })
        })
    }

    pub fn goto(&self, url: &str, limit: Limit<'_>) -> Result<(), Failure> {
        let url = if url.starts_with("localhost") || url.starts_with("127.0.0.1") {
            format!("http://{url}")
        } else {
            url.to_string()
        };
        let watching = self.watch()?;
        let frame = watching.frame.clone();
        let answer = self.call(
            "Page.navigate",
            json!({ "url": url, "frameId": frame, "referrerPolicy": "unsafeUrl" }),
            limit,
        )?;
        if answer["isDownload"] == json!(true) {
            return Err(Failure::failed("page.goto: Download is starting"));
        }
        if let Some(error) = answer["errorText"]
            .as_str()
            .filter(|error| !error.is_empty())
        {
            return Err(Failure::failed(format!("page.goto: {error} at {url}")));
        }
        match answer["loaderId"].as_str() {
            Some(document) => {
                let found = self.navigation(&watching, "page.goto", limit, |navigation| {
                    navigation.new_document
                        && (navigation.document.as_deref() == Some(document)
                            || navigation.error.is_none())
                })?;
                if found.document.as_deref() != Some(document) {
                    return Err(Failure::failed(format!(
                        "page.goto: Navigation to \"{url}\" is interrupted by another navigation to \"{}\"",
                        self.url()
                    )));
                }
            }
            None => {
                self.navigation(&watching, "page.goto", limit, |navigation| {
                    !navigation.new_document
                })?;
            }
        }
        self.wait_for_load_state(LoadState::DomContentLoaded, limit)
    }

    pub fn reload(&self, limit: Limit<'_>) -> Result<(), Failure> {
        let watching = self.watch()?;
        self.call("Page.reload", json!({}), limit)?;
        self.navigation(&watching, "page.reload", limit, |navigation| {
            navigation.new_document || navigation.error.is_some()
        })?;
        self.wait_for_load_state(LoadState::DomContentLoaded, limit)
    }

    pub fn go_back(&self, limit: Limit<'_>) -> Result<(), Failure> {
        self.go(-1, "page.goBack", limit)
    }

    pub fn go_forward(&self, limit: Limit<'_>) -> Result<(), Failure> {
        self.go(1, "page.goForward", limit)
    }

    /// Moves in the history; at either end nothing happens.
    fn go(&self, by: i64, what: &str, limit: Limit<'_>) -> Result<(), Failure> {
        let watching = self.watch()?;
        let history = self.call("Page.getNavigationHistory", json!({}), limit)?;
        let entry = history["currentIndex"]
            .as_i64()
            .and_then(|current| usize::try_from(current + by).ok())
            .and_then(|at| history["entries"].get(at));
        let Some(entry) = entry else {
            return Ok(());
        };
        self.call(
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry["id"] }),
            limit,
        )?;
        self.navigation(&watching, what, limit, |_| true)?;
        self.wait_for_load_state(LoadState::DomContentLoaded, limit)
    }

    /// Waits for the main frame's current document to reach `state`.
    pub fn wait_for_load_state(&self, wanted: LoadState, limit: Limit<'_>) -> Result<(), Failure> {
        self.connection.wait(limit, |state| {
            if let Err(failure) = live(state, &self.target) {
                return Some(Err(failure));
            }
            let page = state.pages.get_mut(&self.target)?;
            if wanted == LoadState::NetworkIdle {
                page.update_idle(std::time::Instant::now());
            }
            let frame: &FrameState = page.frames.get(&page.main)?;
            let reached = match wanted {
                LoadState::DomContentLoaded => frame.parsed,
                LoadState::Load => frame.loaded,
                // Playwright's idle: no request for half a second, after the document loaded.
                LoadState::NetworkIdle => frame.network_idle,
            };
            reached.then_some(Ok(()))
        })
    }

    /// Presses a key or chord wherever the focus is, without waiting for what it starts.
    pub fn press(&self, key: &str, limit: Limit<'_>) -> Result<(), Failure> {
        keys::press(self, key, limit)
    }
}

impl Frame {
    pub fn is_detached(&self) -> bool {
        let state = self.page.connection.lock();
        !state
            .pages
            .get(&self.page.target)
            .is_some_and(|page| page.frames.contains_key(&self.id))
    }

    pub fn locator(&self, selector: Selector) -> Locator {
        Locator::new(self.clone(), selector)
    }

    /// The session and context of one of the frame's worlds, once it has one.
    fn world(&self, isolated: bool, limit: Limit<'_>) -> Result<(String, i64), Fault> {
        self.page
            .connection
            .wait(limit, |state| {
                let page = match live(state, &self.page.target) {
                    Ok(page) => page,
                    Err(failure) => return Some(Err(failure)),
                };
                let Some(frame) = page.frames.get(&self.id) else {
                    return Some(Err(Failure::failed("Frame was detached")));
                };
                if isolated {
                    frame.utility.clone().map(Ok)
                } else {
                    frame.main.clone().map(Ok)
                }
            })
            .map_err(Fault::Fatal)
    }

    pub(super) fn utility(&self, limit: Limit<'_>) -> Result<(String, i64), Fault> {
        self.world(true, limit)
    }

    pub(super) fn main(&self, limit: Limit<'_>) -> Result<(String, i64), Fault> {
        self.world(false, limit)
    }

    /// The number in the frame's element references.
    pub(super) fn seq(&self) -> u32 {
        let state = self.page.connection.lock();
        state
            .pages
            .get(&self.page.target)
            .and_then(|page| page.frames.get(&self.id))
            .map_or(0, |frame| frame.seq)
    }

    /// Calls a function in the page's own world, as `page.evaluate` does.
    pub fn evaluate(
        &self,
        function: &str,
        argument: Value,
        limit: Limit<'_>,
    ) -> Result<Value, Failure> {
        let (session, context) = self.main(limit).map_err(Fault::into_failure)?;
        let answer = self.page.connection.call(
            &session,
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": function,
                "executionContextId": context,
                "arguments": [{ "value": argument }],
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true
            }),
            limit,
        )?;
        super::locator::returned(answer)
            .map(|mut result| result["value"].take())
            .map_err(Fault::into_failure)
    }
}

impl From<Failure> for Fault {
    /// A command Chromium refused is usually about a document that has just gone, so it is
    /// worth another try; everything else ends the call.
    fn from(failure: Failure) -> Fault {
        if failure.kind == FailureKind::Failed {
            Fault::Gone(failure.message)
        } else {
            Fault::Fatal(failure)
        }
    }
}
