//! One Chromium per session and what the tools do with it. Reference:
//! `bin/ubume-browser-backend.js`.
//!
//! What must hold, as in the reference: every address is admitted before it is opened, by every
//! request and again on the page the action ended on; no context exists without the proxy;
//! what was typed into a sensitive field is taken out of everything read back, and such fields
//! are covered in screenshots; a failed check or mask gives no output.

mod inspect;
mod link;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use ubume_core::computer_use::browser::tools::{
    browser_description, safe_browser_url, validate_browser_arguments,
};
use ubume_core::computer_use::browser::{browser_url, is_loopback_url};
use ubume_core::computer_use::types::{ComputerUseRequest, ImageAttachmentRef};
use ubume_core::provider_runtime::local_harness::runtime::transport::Place;
use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value, json};
use ubume_text::js;

use self::inspect::Ref;
pub use self::link::link_address;
use super::engine::{
    Browser, Context, ContextOptions, Failure, FailureKind, Frame, Launch, Limit, LoadState,
    Locator, Page, PageEvent, ProxyAccess, Selector,
};
use super::proxy::BrowserProxy;
use super::worker::{Access, Backend, BrowserProcess, MakeBackend};

/// Stores a screenshot, a PNG, in the attachment folder `<dsh_home>/attachments/v1` with the
/// reference's limits for one, and names it `browser-screenshot.png`.
pub type SaveImage = Arc<dyn Fn(&str, &[u8]) -> Result<ImageAttachmentRef, String> + Send + Sync>;

const LAUNCH_TIME: Duration = Duration::from_secs(30);
const CONTEXT_TIME: Duration = Duration::from_secs(10);
/// Playwright's own limit where the reference gives none.
const DEFAULT_TIME: Duration = Duration::from_secs(30);
const ACTION_MS: f64 = 10_000.0;
const NAVIGATION_MS: f64 = 30_000.0;

const NO_PAGE: &str = "No open browser page. Call browser_open first.";
const SESSION_CLOSED: &str = "Browser session closed. Open a browser again.";
const CLOSED_IN_LAUNCH: &str = "Browser session closed during launch.";
const LAUNCH_FAILED: &str = "Chromium could not launch. Check browser installation, host libraries, desktop display, and Chromium sandbox support. No sandbox bypass is attempted.";
const BOTH_FAILED: &str = "Chromium could not launch in headed or headless mode. Check host libraries and sandbox support; run ubume browser install.";
const EXTERNAL_DENIED: &str = "External browser access is disabled. Redirects to external websites are blocked; enable Ubume network access to visit them.";
const NOT_FOUND: &str = "Element not found. Inspect the page and choose a current target.";
const FALLBACK: &str = " (automatic headed launch unavailable; using headless)";

/// The fields that are always sensitive.
const SENSITIVE: &str = "input[type=\"password\"],[autocomplete*=\"password\"],[autocomplete^=\"cc-\"],[autocomplete=\"one-time-code\"],[name*=\"token\" i]";

/// Makes the worker's backend.
pub fn make(host: Host, save: SaveImage) -> MakeBackend {
    Box::new(move |capability, process| Arc::new(Manager::new(host, capability, process, save)))
}

/// What Ubume found out about the browser on this computer.
struct Capability {
    available: bool,
    reason: String,
    executable: String,
    mode: String,
    headed_supported: bool,
}

pub struct Manager {
    host: Host,
    capability: Capability,
    process: BrowserProcess,
    save: SaveImage,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

/// Why a call failed, before it is put into the stable codes.
enum Error {
    /// The manager's own refusals and those of the address rules.
    Tool(&'static str, String),
    Cancelled,
    Arguments,
    Browser(Failure),
    Other,
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Error {
        Error::Browser(failure)
    }
}

fn refused<T>(code: &'static str, message: impl Into<String>) -> Result<T, Error> {
    Err(Error::Tool(code, message.into()))
}

/// The stable code and message of a failure. The order is the reference's.
fn failure(error: Error, aborted: bool, network: bool) -> (&'static str, String) {
    let code = match &error {
        Error::Tool(code, message) => return (code, message.clone()),
        Error::Arguments => "BROWSER_INVALID_ARGUMENTS",
        _ if aborted => "ABORTED",
        Error::Cancelled => "ABORTED",
        Error::Other => "BROWSER_FAILED",
        Error::Browser(failure) => classify(failure, network),
    };
    let message = match code {
        "ABORTED" => "Browser action cancelled.",
        "BROWSER_TIMEOUT" => {
            "Browser action timed out. Inspect the page and use a bounded wait before retrying."
        }
        "BROWSER_NETWORK_DENIED" => {
            "External browser requests are blocked. Enable network access; localhost remains available."
        }
        "BROWSER_TLS_FAILED" => "TLS validation failed. Check the site's certificate.",
        "BROWSER_NAVIGATION_FAILED" => {
            "Navigation failed. Check the URL and whether the server is running."
        }
        "BROWSER_CLOSED" => "Browser/page closed or crashed. Open a browser again.",
        "BROWSER_INVALID_ARGUMENTS" => "Invalid browser arguments.",
        _ => {
            "Browser action failed. Inspect the page and check the target; no action was retried automatically."
        }
    };
    (code, message.to_string())
}

/// What Chromium's and the engine's words say happened.
fn classify(failure: &Failure, network: bool) -> &'static str {
    if failure.kind == FailureKind::Timeout {
        return "BROWSER_TIMEOUT";
    }
    let message = &failure.message;
    let has = |parts: &[&str]| parts.iter().any(|part| message.contains(part));
    if !network
        && has(&[
            "ERR_BLOCKED_BY_CLIENT",
            "ERR_TUNNEL_CONNECTION_FAILED",
            "ERR_PROXY_CONNECTION_FAILED",
        ])
    {
        "BROWSER_NETWORK_DENIED"
    } else if has(&["ERR_NAME_NOT_RESOLVED", "ERR_CONNECTION_REFUSED"]) {
        "BROWSER_NAVIGATION_FAILED"
    } else if has(&["ERR_CERT_", "ERR_SSL_"]) {
        "BROWSER_TLS_FAILED"
    } else {
        let lower = message.to_ascii_lowercase();
        if ["closed", "crash", "disconnected"]
            .iter()
            .any(|word| lower.contains(word))
        {
            "BROWSER_CLOSED"
        } else {
            "BROWSER_FAILED"
        }
    }
}

/// The calls of one session run one after another, in the order they entered: the reference's
/// `session.tail`.
#[derive(Default)]
struct Turns {
    queue: Mutex<Queue>,
    moved: Condvar,
}

#[derive(Default)]
struct Queue {
    next: u64,
    serving: u64,
    /// Slots given up before their turn came.
    left: HashSet<u64>,
}

/// A call's slot in its session's queue. Dropping it gives the turn to the next.
#[must_use]
pub struct Slot {
    session: Arc<Session>,
    number: u64,
    /// The number under which closing the session finds the call's token.
    call: Option<u64>,
}

impl Slot {
    fn wait(&self) {
        let turns = &self.session.turns;
        drop(
            turns
                .moved
                .wait_while(lock(&turns.queue), |queue| queue.serving != self.number)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(call) = self.call {
            lock(&self.session.cancels).retain(|(of, _)| *of != call);
        }
        let mut queue = lock(&self.session.turns.queue);
        if queue.serving == self.number {
            queue.serving += 1;
            let mut next = queue.serving;
            while queue.left.remove(&next) {
                next += 1;
            }
            queue.serving = next;
        } else {
            queue.left.insert(self.number);
        }
        drop(queue);
        self.session.turns.moved.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the browser's news changes. The news comes from the engine's reader thread, so this is
/// never held while calling into the engine.
#[derive(Default)]
struct State {
    /// Element references, oldest first.
    refs: Vec<(String, Ref)>,
    next_ref: u64,
    epoch: u64,
    page: Option<Page>,
    pages: Vec<Page>,
}

impl State {
    /// Every reference made until now is stale.
    fn changed(&mut self) {
        self.refs.clear();
        self.epoch += 1;
    }

    fn told(&mut self, event: PageEvent) {
        match event {
            PageEvent::Opened(page) => {
                if !self.pages.contains(&page) {
                    self.pages.push(page.clone());
                }
                self.page = Some(page);
            }
            PageEvent::Navigated(_) | PageEvent::Crashed(_) => {}
            PageEvent::Closed(page) => {
                self.pages.retain(|other| other != &page);
                if self.page.as_ref() == Some(&page) {
                    self.page = self.pages.last().cloned();
                }
            }
        }
        self.changed();
    }
}

/// The context and its proxy. Only the call whose turn it is uses them.
#[derive(Default)]
struct Parts {
    context: Option<Context>,
    proxy: Option<BrowserProxy>,
    mode: &'static str,
    fallback: bool,
}

#[derive(Default)]
struct Session {
    turns: Turns,
    state: Arc<Mutex<State>>,
    parts: Mutex<Parts>,
    /// Apart from the parts, so that closing can end a call that is under way.
    browser: Mutex<Option<Arc<Browser>>>,
    /// The network access of the call under way.
    network: Arc<AtomicBool>,
    disposed: AtomicBool,
    /// The calls of this session by number, to cancel when it closes.
    cancels: Mutex<Vec<(u64, CancelToken)>>,
    calls: AtomicU64,
    /// What was typed into sensitive fields, in the order it was.
    secrets: Mutex<Vec<String>>,
}

impl Session {
    fn browser(&self) -> Option<Arc<Browser>> {
        lock(&self.browser).clone()
    }

    /// Asks Chromium to end, and ends it if it does not.
    fn close_browser(&self) {
        if let Some(browser) = self.browser() {
            browser.close();
        }
    }

    /// Replaces every secret with `[redacted]` and control characters with spaces.
    fn scrub(&self, value: &str) -> String {
        let mut result = value.to_string();
        for secret in lock(&self.secrets).iter() {
            result = result.replace(secret.as_str(), "[redacted]");
        }
        result
            .chars()
            .map(|c| match c {
                '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f' => ' ',
                other => other,
            })
            .collect()
    }

    /// The live page.
    fn current(&self) -> Result<Page, Error> {
        let page = lock(&self.state).page.clone();
        match (self.browser(), page) {
            (Some(browser), Some(page)) if browser.is_connected() && !page.is_closed() => Ok(page),
            _ => refused("BROWSER_CLOSED", NO_PAGE),
        }
    }
}

fn within(cancel: &CancelToken, time: Duration) -> Limit<'_> {
    Limit {
        deadline: Instant::now() + time,
        cancel,
    }
}

fn check(cancel: &CancelToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

/// JavaScript's truthiness.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// JavaScript's `String(value)`.
fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// Whether the arguments name an element. Typing cannot use `text`.
fn has_target(args: &Object, typing: bool) -> bool {
    ["element", "role", "selector"]
        .iter()
        .any(|key| args.contains_key(*key))
        || (!typing && args.contains_key("text"))
}

/// The given `timeoutMs`, or `default`.
fn time(args: &Object, default: f64) -> Duration {
    let given = args.get("timeoutMs").and_then(Value::as_f64);
    Duration::from_millis(given.unwrap_or(default) as u64)
}

/// The switches the reference adds to Playwright's.
pub fn chromium_args(host: &Host, headless: bool) -> Vec<String> {
    let mut args = vec!["--force-webrtc-ip-handling-policy=disable_non_proxied_udp".to_string()];
    if !headless && host.env.is_truthy("WAYLAND_DISPLAY") && !host.env.is_truthy("DISPLAY") {
        args.push("--ozone-platform=wayland".to_string());
    }
    args
}

impl Manager {
    /// `capability` is what `initialize` carries.
    pub fn new(
        host: Host,
        capability: &Value,
        process: BrowserProcess,
        save: SaveImage,
    ) -> Manager {
        let text = |key: &str| {
            capability
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let capability = Capability {
            available: text("status") == "available",
            reason: text("reason"),
            executable: text("executablePath"),
            mode: text("mode"),
            headed_supported: capability.get("headedSupported") == Some(&Value::Bool(true)),
        };
        Manager {
            host,
            capability,
            process,
            save,
            sessions: Mutex::default(),
        }
    }

    fn session(&self, id: &str) -> Arc<Session> {
        Arc::clone(lock(&self.sessions).entry(id.to_string()).or_default())
    }

    // -- Order ---------------------------------------------------------------
    //
    // The reference's calls take effect in the order they arrive. Each call waits for its
    // place in that order, enters its session's queue, releases the place, and only then
    // waits for its turn and runs.

    /// Enters the session's queue, without waiting for a turn. A call that runs gives its
    /// token, so that closing the session cancels it.
    fn enter(&self, session_id: &str, cancel: Option<&CancelToken>) -> Slot {
        let session = self.session(session_id);
        let call = cancel.map(|cancel| {
            let call = session.calls.fetch_add(1, Ordering::Relaxed);
            lock(&session.cancels).push((call, cancel.clone()));
            call
        });
        let number = {
            let mut queue = lock(&session.turns.queue);
            queue.next += 1;
            queue.next - 1
        };
        Slot {
            session,
            number,
            call,
        }
    }

    /// Carries out the call of this slot, when its turn comes.
    fn run_call(
        &self,
        place: Slot,
        request: &ComputerUseRequest,
        access: &Access,
        cancel: &CancelToken,
    ) -> Value {
        place.wait();
        let session = &place.session;
        let done = (|| {
            check(cancel)?;
            if session.disposed.load(Ordering::SeqCst) {
                return refused("BROWSER_CLOSED", SESSION_CLOSED);
            }
            validate_browser_arguments(request.tool.id(), &request.arguments)
                .map_err(|_| Error::Arguments)?;
            session.network.store(access.network, Ordering::SeqCst);
            let value = self.perform(session, request, access, cancel)?;
            check(cancel)?;
            Ok(value)
        })();
        match done {
            Ok(value) => json!({ "ok": true, "value": value }),
            Err(error) => {
                let (code, message) = failure(error, cancel.is_cancelled(), access.network);
                json!({ "ok": false, "error": { "code": code, "message": session.scrub(&message) } })
            }
        }
    }

    /// Describes what an interaction would target, when its turn comes.
    fn run_describe(
        &self,
        place: Slot,
        arguments: &Object,
        typing: bool,
        cancel: &CancelToken,
    ) -> Result<Value, String> {
        place.wait();
        self.describe(&place.session, arguments, typing, cancel)
            .map_err(|error| failure(error, cancel.is_cancelled(), true).1)
    }

    /// Closes the session as of now: its calls are cancelled and no later one acts. What is
    /// left to do, and waits, is [`Manager::finish_close`]. `None` when there is no session.
    fn begin_close(&self, session_id: &str) -> Option<Slot> {
        let session = lock(&self.sessions).get(session_id).cloned()?;
        session.disposed.store(true, Ordering::SeqCst);
        for (_, cancel) in lock(&session.cancels).clone() {
            cancel.cancel();
        }
        Some(self.enter(session_id, None))
    }

    /// Ends the browser of a session that [`Manager::begin_close`] closed, and forgets it.
    fn finish_close(&self, place: Slot) {
        let session = &place.session;
        // Ends a call that is under way, which the turn then waits for.
        session.close_browser();
        place.wait();
        // That call may have started another browser.
        session.close_browser();
        *lock(&session.browser) = None;
        {
            let mut parts = lock(&session.parts);
            parts.context = None;
            parts.proxy = None;
        }
        {
            let mut state = lock(&session.state);
            state.page = None;
            state.pages.clear();
            state.refs.clear();
        }
        lock(&session.secrets).clear();
        lock(&self.sessions).retain(|_, other| !Arc::ptr_eq(other, session));
    }

    // -- Session startup ----------------------------------------------------

    /// Makes sure the session has a live browser, context and page.
    fn open(&self, session: &Session, args: &Object, cancel: &CancelToken) -> Result<(), Error> {
        let given = args.get("mode").and_then(Value::as_str);
        let configured = given.unwrap_or(&self.capability.mode);
        let mode = match configured {
            "auto" if self.capability.headed_supported => "headed",
            "auto" => "headless",
            "headed" => "headed",
            _ => "headless",
        };
        let connected = session
            .browser()
            .is_some_and(|browser| browser.is_connected());
        let mut parts = lock(&session.parts);
        if connected && parts.context.is_some() {
            if given.is_some() && configured != "auto" && mode != parts.mode {
                return refused(
                    "BROWSER_MODE_CONFLICT",
                    "Close the existing browser before changing its display mode.",
                );
            }
            let page = lock(&session.state).page.clone();
            if page.is_none_or(|page| page.is_closed()) {
                self.new_page(session, &parts, cancel)?;
            }
            return Ok(());
        }
        if !self.capability.available {
            return refused("BROWSER_UNAVAILABLE", self.capability.reason.clone());
        }
        session.close_browser();
        parts.context = None;
        // The proxy comes first: when it cannot start, nothing does.
        parts.proxy = None;
        let network = Arc::clone(&session.network);
        let proxy = BrowserProxy::start(Arc::new(move |url| {
            network.load(Ordering::SeqCst) || is_loopback_url(url)
        }))
        .map_err(|_| Error::Other)?;
        let browser = Arc::new(self.launch(&mut parts, mode, configured)?);
        let pid = browser.pid();
        (self.process)(pid, false);
        let process = Arc::clone(&self.process);
        let state: Weak<Mutex<State>> = Arc::downgrade(&session.state);
        browser.on_close(move || {
            process(pid, true);
            if let Some(state) = state.upgrade() {
                lock(&state).changed();
            }
        });
        *lock(&session.browser) = Some(Arc::clone(&browser));
        if cancel.is_cancelled() || session.disposed.load(Ordering::SeqCst) {
            browser.close();
            check(cancel)?;
            return refused("BROWSER_CLOSED", CLOSED_IN_LAUNCH);
        }
        parts.context = Some(self.context(session, &browser, &proxy, cancel)?);
        parts.proxy = Some(proxy);
        self.new_page(session, &parts, cancel)?;
        check(cancel)
    }

    /// Starts Chromium. In `auto` mode a failed headed start gets one headless try.
    fn launch(&self, parts: &mut Parts, mode: &str, configured: &str) -> Result<Browser, Error> {
        // The reference cannot cancel a start; it looks at the cancellation afterwards.
        let never = CancelToken::new();
        let start = |headless: bool| {
            let args = chromium_args(&self.host, headless);
            Browser::launch(
                &Launch {
                    host: &self.host,
                    executable: &self.capability.executable,
                    headless,
                    args: &args,
                },
                within(&never, LAUNCH_TIME),
            )
        };
        if let Ok(browser) = start(mode == "headless") {
            parts.mode = if mode == "headless" {
                "headless"
            } else {
                "headed"
            };
            return Ok(browser);
        }
        if configured != "auto" || mode != "headed" {
            return refused("BROWSER_LAUNCH_FAILED", LAUNCH_FAILED);
        }
        let Ok(browser) = start(true) else {
            return refused("BROWSER_LAUNCH_FAILED", BOTH_FAILED);
        };
        parts.mode = "headless";
        parts.fallback = true;
        Ok(browser)
    }

    /// The isolated context. Its requests go through the proxy, and each is asked about.
    fn context(
        &self,
        session: &Session,
        browser: &Browser,
        proxy: &BrowserProxy,
        cancel: &CancelToken,
    ) -> Result<Context, Error> {
        let network = Arc::clone(&session.network);
        let state = Arc::downgrade(&session.state);
        let options = ContextOptions {
            width: 1280,
            height: 720,
            proxy: ProxyAccess {
                url: proxy.url().to_string(),
                username: proxy.username().to_string(),
                password: proxy.password().to_string(),
            },
            // HTTP(S) without credentials, and only loopback without network access.
            allowed: Arc::new(move |url| browser_url(url, network.load(Ordering::SeqCst)).is_ok()),
            events: Arc::new(move |event| {
                if let Some(state) = state.upgrade() {
                    lock(&state).told(event);
                }
            }),
        };
        Ok(browser.new_context(options, within(cancel, CONTEXT_TIME))?)
    }

    fn new_page(
        &self,
        session: &Session,
        parts: &Parts,
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        let Some(context) = &parts.context else {
            return Err(Error::Other);
        };
        let page = context.new_page(within(cancel, DEFAULT_TIME))?;
        // The news of the page may still be on its way.
        let mut state = lock(&session.state);
        if !state.pages.contains(&page) {
            state.pages.push(page.clone());
        }
        state.page = Some(page);
        Ok(())
    }

    // -- Target resolution ----------------------------------------------------

    /// The arguments as exactly one element.
    fn target(
        &self,
        session: &Session,
        args: &Object,
        cancel: &CancelToken,
    ) -> Result<Locator, Error> {
        let page = session.current()?;
        let element = args.get("element");
        let stale = || {
            Error::Tool(
                "BROWSER_STALE_REFERENCE",
                format!(
                    "Element {} is no longer available. Inspect the page again.",
                    string(element)
                ),
            )
        };
        let by_reference = truthy(element);
        let main: Frame = page.main_frame();
        let locator = if by_reference {
            let id = string(element);
            let (known, epoch) = {
                let state = lock(&session.state);
                let known = state.refs.iter().find(|(of, _)| *of == id);
                (known.map(|(_, known)| known.clone()), state.epoch)
            };
            let known = known
                .filter(|known| known.epoch == epoch && !known.frame.is_detached())
                .ok_or_else(stale)?;
            known.frame.locator(Selector::AriaRef(known.native))
        } else if truthy(args.get("role")) {
            main.locator(Selector::Role {
                role: string(args.get("role")),
                name: string(args.get("name")),
            })
        } else if truthy(args.get("selector")) {
            main.locator(Selector::Css(string(args.get("selector"))))
        } else {
            main.locator(Selector::Text(string(args.get("text"))))
        };
        check(cancel)?;
        let count = locator.count(within(cancel, DEFAULT_TIME))?;
        let index = args.get("index").filter(|index| truthy(Some(index)));
        let index = index.map(|index| index.as_f64().unwrap_or(f64::NAN));
        if count == 0 || index.is_some_and(|index| index > count as f64) {
            return Err(if by_reference {
                stale()
            } else {
                Error::Tool("BROWSER_ELEMENT_NOT_FOUND", NOT_FOUND.to_string())
            });
        }
        match index {
            Some(index) => Ok(locator.nth((index - 1.0) as usize)),
            None if count > 1 => refused(
                "BROWSER_AMBIGUOUS_TARGET",
                format!(
                    "{count} elements match. Inspect again and use an element reference or a one-based index."
                ),
            ),
            None => Ok(locator),
        }
    }

    // -- Approval identity ---------------------------------------------------

    fn describe(
        &self,
        session: &Session,
        args: &Object,
        typing: bool,
        cancel: &CancelToken,
    ) -> Result<Value, Error> {
        check(cancel)?;
        let page = session.current()?;
        let limit = || within(cancel, Duration::from_millis(ACTION_MS as u64));
        let locator = if has_target(args, typing) {
            self.target(session, args, cancel)?
        } else {
            let focused = page
                .main_frame()
                .locator(Selector::Css(":focus".to_string()));
            if focused.count(within(cancel, DEFAULT_TIME))? > 0 {
                focused
            } else {
                page.main_frame().locator(Selector::Css("body".to_string()))
            }
        };
        let editable = locator.evaluate(
            "(el) => el.matches(\"input,textarea,select,[contenteditable]\")",
            Value::Null,
            limit(),
        )?;
        let mut label = locator
            .attribute("aria-label", limit())?
            .unwrap_or_default();
        if label.is_empty() {
            label = if truthy(Some(&editable)) {
                args.get("name")
                    .filter(|name| !name.is_null())
                    .map_or_else(|| "form field".to_string(), |name| string(Some(name)))
            } else {
                locator.inner_text(limit()).unwrap_or_default()
            };
        }
        if label.is_empty() {
            label = ["element", "name"]
                .iter()
                .find_map(|key| args.get(*key).filter(|value| !value.is_null()))
                .map_or_else(
                    || "focused element".to_string(),
                    |value| string(Some(value)),
                );
        }
        let shape = locator.evaluate(
            "(el) => [\n  el.tagName,\n  el.getAttribute(\"role\"),\n  el.getAttribute(\"aria-label\"),\n  el.getAttribute(\"href\"),\n  el.getAttribute(\"type\"),\n  el.getAttribute(\"name\"),\n  el.getAttribute(\"autocomplete\"),\n  el.getAttribute(\"formaction\"),\n  el.form?.getAttribute?.(\"action\") ?? null,\n  el.textContent,\n].join(`\\n`)",
            Value::Null,
            limit(),
        )?;
        let url = page.url();
        let target_key = if truthy(args.get("element")) {
            format!("ref:{}", string(args.get("element")))
        } else if truthy(args.get("selector")) {
            format!("css:{}", string(args.get("selector")))
        } else if truthy(args.get("role")) {
            let name = args.get("name").filter(|name| !name.is_null());
            let name = name.map_or_else(String::new, |name| string(Some(name)));
            format!("role:{}:{name}", string(args.get("role")))
        } else if truthy(args.get("text")) {
            format!("text:{}", string(args.get("text")))
        } else {
            "focused".to_string()
        };
        let hash: String = Sha256::digest(shape.as_str().unwrap_or_default().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let epoch = lock(&session.state).epoch;
        Ok(json!({
            "description": format!(
                "{} on {}",
                js::slice(&session.scrub(&label), 0, 120),
                session.scrub(&safe_browser_url(&url))
            ),
            "identity": format!("{epoch}:{}:{target_key}:{hash}", link::origin(&url)),
        }))
    }

    // -- Tool execution ------------------------------------------------------

    /// One checked call, and the page as it is afterwards.
    fn perform(
        &self,
        session: &Session,
        request: &ComputerUseRequest,
        access: &Access,
        cancel: &CancelToken,
    ) -> Result<Value, Error> {
        let tool = request.tool.id();
        let args = &request.arguments;
        let network = access.network;
        let address = |value: Option<&Value>| {
            browser_url(&string(value), network)
                .map_err(|error| Error::Tool(error.code, error.message))
        };
        if tool == "browser_close" {
            session.close_browser();
            let mut parts = lock(&session.parts);
            parts.proxy = None;
            parts.context = None;
            *lock(&session.browser) = None;
            let mut state = lock(&session.state);
            state.page = None;
            state.pages.clear();
            state.changed();
            lock(&session.secrets).clear();
            return Ok(json!({
                "summary": "Browser closed; authentication and references discarded.",
            }));
        }
        if tool == "browser_open" {
            if truthy(args.get("url")) {
                address(args.get("url"))?;
            }
            self.open(session, args, cancel)?;
            if truthy(args.get("url")) {
                let page = session.current()?;
                let url = address(args.get("url"))?;
                page.goto(&url, within(cancel, time(args, NAVIGATION_MS)))?;
            }
        }
        let page = session.current()?;
        let default = if matches!(
            tool,
            "browser_open"
                | "browser_navigate"
                | "browser_back"
                | "browser_forward"
                | "browser_reload"
        ) {
            NAVIGATION_MS
        } else {
            ACTION_MS
        };
        let time = time(args, default);
        let limit = || within(cancel, time);
        if tool != "browser_open" && tool != "browser_inspect" {
            self.inspect(session, cancel, None)?;
        }
        let target = if has_target(args, tool == "browser_type") && tool != "browser_wait" {
            Some(self.target(session, args, cancel)?)
        } else {
            None
        };
        let required = || target.as_ref().ok_or(Error::Other);
        match tool {
            "browser_navigate" => page.goto(&address(args.get("url"))?, limit())?,
            "browser_click" => required()?.click(limit())?,
            "browser_type" => {
                let target = required()?;
                let text = string(args.get("text"));
                // A sensitive field's text becomes a secret of the session.
                let sensitive = args.get("sensitive") == Some(&Value::Bool(true))
                    || truthy(Some(&target.evaluate_apart(
                        "function(fields) { return this.matches(fields); }",
                        json!(SENSITIVE),
                        limit(),
                    )?));
                if sensitive {
                    let mut secrets = lock(&session.secrets);
                    if !secrets.contains(&text) && !text.is_empty() {
                        secrets.push(text.clone());
                    }
                    drop(secrets);
                    target.evaluate_apart(
                        "function() { this.setAttribute(\"data-ubume-sensitive\", \"true\"); }",
                        Value::Null,
                        limit(),
                    )?;
                }
                if truthy(args.get("append")) {
                    target.press("End", limit())?;
                    target.press_sequentially(&text, limit())?;
                } else {
                    target.fill(&text, limit())?;
                }
            }
            "browser_press" => {
                let key = string(args.get("key"));
                match &target {
                    Some(target) => target.press(&key, limit())?,
                    None => page.press(&key, limit())?,
                }
            }
            "browser_select" => {
                let by = if args.get("by").and_then(Value::as_str) == Some("label") {
                    "label"
                } else {
                    "value"
                };
                let options: Vec<Value> = args
                    .get("values")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|value| {
                        let mut option = Object::new();
                        option.insert(by.to_string(), value.clone());
                        Value::Object(option)
                    })
                    .collect();
                required()?.select_options(Value::Array(options), limit())?;
            }
            "browser_scroll" => {
                let html = || page.main_frame().locator(Selector::Css("html".to_string()));
                let element = target.clone().unwrap_or_else(html);
                let pixels = args.get("pixels").filter(|pixels| !pixels.is_null());
                element.evaluate(
                    "(el, { direction, pixels }) => {\n  const target = el === document.documentElement ? document.scrollingElement ?? el : el;\n  target.scrollTo({ top: direction === \"top\" ? 0 : direction === \"bottom\" ? target.scrollHeight : target.scrollTop + (direction === \"up\" ? -pixels : pixels), behavior: \"instant\" });\n}",
                    json!({
                        "direction": string(args.get("direction")),
                        "pixels": pixels.cloned().unwrap_or_else(|| json!(600)),
                    }),
                    limit(),
                )?;
            }
            "browser_back" => page.go_back(limit())?,
            "browser_forward" => page.go_forward(limit())?,
            "browser_reload" => page.reload(limit())?,
            "browser_wait" => {
                if truthy(args.get("delayMs")) {
                    let delay = args.get("delayMs").and_then(Value::as_f64).unwrap_or(0.0);
                    pause(Duration::from_millis(delay as u64), cancel)?;
                } else if truthy(args.get("loadState")) {
                    let wanted = match string(args.get("loadState")).as_str() {
                        "load" => LoadState::Load,
                        "networkidle" => LoadState::NetworkIdle,
                        _ => LoadState::DomContentLoaded,
                    };
                    page.wait_for_load_state(wanted, limit())?;
                } else {
                    let pending = if truthy(args.get("element")) {
                        self.target(session, args, cancel)?
                    } else if truthy(args.get("selector")) {
                        page.main_frame()
                            .locator(Selector::Css(string(args.get("selector"))))
                    } else {
                        page.main_frame()
                            .locator(Selector::Text(string(args.get("text"))))
                    };
                    pending.wait_visible(limit())?;
                }
            }
            "browser_screenshot" => {
                return self.screenshot(&page, target.as_ref(), limit(), &access.dsh_home);
            }
            _ => {}
        }
        let scope = if tool == "browser_inspect" {
            target.as_ref()
        } else {
            None
        };
        let mut result = self.inspect(session, cancel, scope)?;
        // Judged on the page the action ended on, so that no redirect or form gets around it.
        let url = session.current()?.url();
        if !network && !is_loopback_url(&url) && url != "about:blank" {
            return refused("BROWSER_NETWORK_DENIED", EXTERNAL_DENIED);
        }
        if tool != "browser_inspect" {
            let mut summary = browser_description(tool, args);
            if lock(&session.parts).fallback {
                summary.push_str(FALLBACK);
            }
            result["summary"] = Value::from(summary);
        }
        Ok(result)
    }

    /// A screenshot with every sensitive field of every frame covered, kept as an attachment.
    fn screenshot(
        &self,
        page: &Page,
        target: Option<&Locator>,
        limit: Limit<'_>,
        dsh_home: &str,
    ) -> Result<Value, Error> {
        let fields = format!("{SENSITIVE},[data-ubume-sensitive=\"true\"]");
        let picture = page.screenshot_without(target, &Selector::Css(fields), limit)?;
        let folder = self.host.flavor().join(&[dsh_home, "attachments", "v1"]);
        let image = (self.save)(&folder, &picture).map_err(|message| {
            // The store's words are judged like any other failure's.
            Error::Browser(Failure {
                kind: FailureKind::Failed,
                message,
            })
        })?;
        let hash = js::slice(&image.attachment_id, "sha256:".len() as i64, i64::MAX);
        let path = self
            .host
            .flavor()
            .join(&[&folder, "objects", js::slice(hash, 0, 2), hash]);
        let summary = format!(
            "Screenshot saved ({}×{}); sensitive fields masked.",
            image.width, image.height
        );
        Ok(json!({ "summary": summary, "image": attachment(&image), "artifactPath": path }))
    }
}

/// The reference of a stored picture, with its keys in the order the store writes them.
fn attachment(image: &ImageAttachmentRef) -> Value {
    let mut value = json!({
        "attachmentId": image.attachment_id,
        "mediaType": image.media_type,
        "width": image.width,
        "height": image.height,
        "bytes": image.bytes,
    });
    if let Some(name) = &image.name {
        value["name"] = json!(name);
    }
    if let Some(original) = &image.original_dimensions {
        value["originalDimensions"] = json!(original);
    }
    value
}

/// Waits, unless cancelled.
fn pause(time: Duration, cancel: &CancelToken) -> Result<(), Error> {
    let until = Instant::now() + time;
    loop {
        check(cancel)?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
}

impl Backend for Manager {
    fn execute(
        &self,
        request: &ComputerUseRequest,
        access: &Access,
        cancel: &CancelToken,
        place: Place,
    ) -> Value {
        place.wait();
        let slot = self.enter(&request.session_id, Some(cancel));
        place.release();
        self.run_call(slot, request, access, cancel)
    }

    fn approval_state(
        &self,
        session_id: &str,
        arguments: &Object,
        typing: bool,
        cancel: &CancelToken,
        place: Place,
    ) -> Result<Value, String> {
        place.wait();
        let slot = self.enter(session_id, None);
        place.release();
        self.run_describe(slot, arguments, typing, cancel)
    }

    fn close_session(&self, session_id: &str, place: Place) {
        place.wait();
        let slot = self.begin_close(session_id);
        place.release();
        if let Some(slot) = slot {
            self.finish_close(slot);
        }
    }

    fn shutdown(&self) {
        let ids: Vec<String> = lock(&self.sessions).keys().cloned().collect();
        let places: Vec<Slot> = ids.iter().filter_map(|id| self.begin_close(id)).collect();
        thread::scope(|scope| {
            for place in places {
                scope.spawn(move || self.finish_close(place));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::computer_use::types::BrowserToolName;
    use ubume_core::provider_runtime::local_harness::runtime::transport::Places;

    fn said(message: &str, network: bool) -> &'static str {
        let failure = Failure {
            kind: FailureKind::Failed,
            message: message.to_string(),
        };
        classify(&failure, network)
    }

    #[test]
    fn chromium_words_give_the_reference_codes_in_its_order() {
        let cases = [
            ("net::ERR_BLOCKED_BY_CLIENT", "BROWSER_NETWORK_DENIED"),
            (
                "net::ERR_TUNNEL_CONNECTION_FAILED",
                "BROWSER_NETWORK_DENIED",
            ),
            ("net::ERR_PROXY_CONNECTION_FAILED", "BROWSER_NETWORK_DENIED"),
            ("net::ERR_NAME_NOT_RESOLVED", "BROWSER_NAVIGATION_FAILED"),
            (
                "net::ERR_CONNECTION_REFUSED at /closed",
                "BROWSER_NAVIGATION_FAILED",
            ),
            ("net::ERR_CERT_AUTHORITY_INVALID", "BROWSER_TLS_FAILED"),
            ("net::ERR_SSL_PROTOCOL_ERROR", "BROWSER_TLS_FAILED"),
            ("Page Crashed", "BROWSER_CLOSED"),
            ("Browser has been closed", "BROWSER_CLOSED"),
            ("Frame was detached", "BROWSER_FAILED"),
        ];
        for (message, code) in cases {
            assert_eq!(said(message, false), code, "{message}");
        }
        // With network access a blocked request is not the policy's doing.
        assert_eq!(said("net::ERR_BLOCKED_BY_CLIENT", true), "BROWSER_FAILED");
    }

    /// A manager whose browser cannot be had, which is enough to watch the order of calls.
    fn without_browser() -> Manager {
        let capability = json!({ "status": "unavailable", "reason": "none", "mode": "auto" });
        Manager::new(
            Host::current(),
            &capability,
            Arc::new(|_, _| {}),
            Arc::new(|_, _| Err(String::new())),
        )
    }

    fn request() -> (ComputerUseRequest, Access) {
        let request = ComputerUseRequest {
            session_id: "s".to_string(),
            call_id: "c".to_string(),
            tool: BrowserToolName::BrowserOpen,
            arguments: Object::new(),
        };
        let access = Access {
            network: false,
            dsh_home: String::new(),
        };
        (request, access)
    }

    fn code(answer: &Value) -> String {
        string(answer["error"].get("code"))
    }

    fn run(manager: &Manager, slot: Slot, cancel: &CancelToken) -> String {
        let (request, access) = request();
        code(&manager.run_call(slot, &request, &access, cancel))
    }

    #[test]
    fn calls_enter_their_queue_in_the_order_they_arrived() {
        let manager = without_browser();
        let mut places = Places::new();
        let (first, second) = (places.next(), places.next());
        let (request, access) = request();
        thread::scope(|scope| {
            let late =
                scope.spawn(|| manager.execute(&request, &access, &CancelToken::new(), second));
            thread::sleep(Duration::from_millis(100));
            // The second to arrive has not entered before the first.
            assert!(lock(&manager.sessions).is_empty());
            manager.close_session("s", first);
            assert_eq!(code(&late.join().expect("the call")), "BROWSER_UNAVAILABLE");
        });
    }

    #[test]
    fn calls_run_in_the_order_they_entered() {
        let manager = without_browser();
        let cancel = CancelToken::new();
        let first = manager.enter("s", Some(&cancel));
        let left = manager.enter("s", Some(&cancel));
        let last = manager.enter("s", Some(&cancel));
        // A slot given up before its turn does not hold up the queue.
        drop(left);
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                run(&manager, last, &cancel);
                done.store(true, Ordering::SeqCst);
            });
            thread::sleep(Duration::from_millis(100));
            assert!(!done.load(Ordering::SeqCst));
            run(&manager, first, &cancel);
        });
        assert!(done.load(Ordering::SeqCst));
    }

    #[test]
    fn closing_a_session_takes_effect_at_once() {
        let manager = without_browser();
        let cancel = CancelToken::new();
        let before = manager.enter("s", Some(&cancel));
        let closing = manager.begin_close("s").expect("a session");
        assert!(cancel.is_cancelled());
        let after = manager.enter("s", Some(&CancelToken::new()));
        assert_eq!(run(&manager, before, &cancel), "ABORTED");
        thread::scope(|scope| {
            let late = scope.spawn(|| run(&manager, after, &CancelToken::new()));
            manager.finish_close(closing);
            assert_eq!(late.join().expect("the call"), "BROWSER_CLOSED");
        });
        // Then the session is a new one.
        let slot = manager.enter("s", Some(&CancelToken::new()));
        assert_eq!(
            run(&manager, slot, &CancelToken::new()),
            "BROWSER_UNAVAILABLE"
        );
    }

    #[test]
    fn wayland_is_asked_for_only_without_an_x_display_and_with_a_window() {
        let mut host = Host::current();
        host.env.set("WAYLAND_DISPLAY", "wayland-0");
        host.env.set("DISPLAY", "");
        let webrtc = "--force-webrtc-ip-handling-policy=disable_non_proxied_udp";
        assert_eq!(chromium_args(&host, true), [webrtc]);
        assert_eq!(
            chromium_args(&host, false),
            [webrtc, "--ozone-platform=wayland"]
        );
        host.env.set("DISPLAY", ":0");
        assert_eq!(chromium_args(&host, false), [webrtc]);
    }
}
