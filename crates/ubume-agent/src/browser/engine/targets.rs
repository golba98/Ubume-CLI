//! Targets: pages, frames of other sites and workers. Each one of a context of ours is held
//! before its first request until every request it makes is intercepted; one that cannot be
//! set up is closed. Everything else is let go.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ubume_json::{Value, json};

use super::connection::{Effect, Kind, Session, State};
use super::frames::{PageState, WORLD, forget_contexts};
use super::{Failure, FailureKind};

/// Playwright's init script for `serviceWorkers: "block"`.
const BLOCK_SERVICE_WORKERS: &str = "\nif (navigator.serviceWorker) navigator.serviceWorker.register = async () => { console.warn('Service Worker registration blocked by Playwright'); };\n";

/// Playwright's default fonts of a headless browser, by the platform it runs on.
const FONTS: &str = include_str!("fonts.json");

type Command = (&'static str, Value);

/// Whether a command of a target's setup keeps its traffic under control: the interception,
/// the block on service workers, and the hold on what it starts. A target that refuses one
/// of these is closed; any other refusal is ignored, as Playwright ignores it.
fn keeps_control(method: &str, params: &Value) -> bool {
    matches!(method, "Fetch.enable" | "Target.setAutoAttach")
        || params["source"] == json!(BLOCK_SERVICE_WORKERS)
}

fn auto_attach() -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
}

fn interception() -> [Command; 3] {
    [
        ("Network.enable", json!({})),
        ("Network.setCacheDisabled", json!({ "cacheDisabled": true })),
        (
            "Fetch.enable",
            json!({
                "handleAuthRequests": true,
                "patterns": [{ "urlPattern": "*", "requestStage": "Request" }]
            }),
        ),
    ]
}

impl State {
    pub fn event(
        &mut self,
        session: &str,
        method: &str,
        params: &Value,
        effects: &mut Vec<Effect>,
    ) {
        match method {
            "Target.attachedToTarget" => self.attached(session, params),
            "Target.detachedFromTarget" => self.detached(session, params, effects),
            _ if method.starts_with("Network.") || method.starts_with("Fetch.") => {
                self.network_event(session, method, params, effects);
            }
            _ => self.page_event(session, method, params, effects),
        }
    }

    /// Lets a target run and lets go of it: nothing of ours is in it.
    fn let_go(&mut self, parent: &str, session: &str) {
        self.tell(session, "Runtime.runIfWaitingForDebugger", json!({}));
        self.tell(
            parent,
            "Target.detachFromTarget",
            json!({ "sessionId": session }),
        );
    }

    fn attached(&mut self, parent: &str, params: &Value) {
        let session = params["sessionId"].as_str().unwrap_or("").to_string();
        let info = &params["targetInfo"];
        let kind = info["type"].as_str().unwrap_or("");
        let target = info["targetId"].as_str().unwrap_or("").to_string();
        let (context, page) = if parent.is_empty() {
            let context = info["browserContextId"].as_str().unwrap_or("");
            if !self.contexts.contains_key(context) {
                if kind != "browser" {
                    self.let_go(parent, &session);
                }
                return;
            }
            (context.to_string(), None)
        } else {
            let Some(found) = self.sessions.get(parent) else {
                return;
            };
            (found.context.clone(), found.page.clone())
        };
        let add = |state: &mut State, kind: Kind, page: Option<String>| {
            state.sessions.insert(
                session.clone(),
                Session {
                    page,
                    context: context.clone(),
                    target: target.clone(),
                    kind,
                    crashed: false,
                    lifecycle: false,
                },
            );
        };
        match (parent.is_empty(), kind) {
            (true, "page") => {
                add(self, Kind::Page, Some(target.clone()));
                self.new_page(&session, &target, &context, info["openerId"].as_str());
            }
            (false, "iframe") => {
                let Some(page) = page else { return };
                let Some(found) = self.pages.get_mut(&page) else {
                    return;
                };
                if !found.frames.contains_key(&target)
                    && let Some(above) = info["parentFrameId"].as_str()
                {
                    found.attach(&target, Some(above));
                }
                // A frame nothing is known about stays held.
                if !found.frames.contains_key(&target) {
                    return;
                }
                found.remove_children(&target);
                // The new process has worlds of its own.
                if let Some(frame) = found.frames.get_mut(&target) {
                    frame.main = None;
                    frame.utility = None;
                    frame.script = None;
                    frame.session = Some(session.clone());
                    frame.swapped = false;
                }
                add(self, Kind::Frame, Some(page));
                self.set_up_frames(&session, &target);
            }
            // A worker of a page has no interception of its own: its requests are paused in the
            // session of the page.
            (false, "worker") => {
                add(self, Kind::Worker, page);
                let [network, cache, _] = interception();
                self.set_up(
                    &session,
                    &target,
                    vec![network, cache, ("Target.setAutoAttach", auto_attach())],
                );
            }
            // Shared workers, and anything unforeseen: intercepted, or closed.
            _ => {
                add(self, Kind::Worker, page);
                let mut commands = interception().to_vec();
                commands.push(("Target.setAutoAttach", auto_attach()));
                self.set_up(&session, &target, commands);
            }
        }
    }

    /// Sends a target's setup and lets it run once its interception is confirmed. A window
    /// a script opened answers most of the rest only when it runs, so those are not waited
    /// for: Chromium takes them in the order they were written, before the resume.
    fn set_up(&mut self, session: &str, target: &str, commands: Vec<Command>) {
        let intercepted = commands.iter().any(|(method, _)| *method == "Fetch.enable");
        let gates = move |method: &str| {
            !intercepted || matches!(method, "Fetch.enable" | "Target.setAutoAttach")
        };
        let held = commands.iter().filter(|(method, _)| gates(method)).count();
        let held = Arc::new(AtomicUsize::new(held));
        let left = Arc::new(AtomicUsize::new(commands.len()));
        for (method, params) in commands {
            let (held, left) = (held.clone(), left.clone());
            let (session_id, target) = (session.to_string(), target.to_string());
            let control = keeps_control(method, &params);
            self.then(session, method, params, move |state, result, effects| {
                match result {
                    Ok(result) => {
                        state.set_up_step(&session_id, &target, method, &result, effects);
                    }
                    Err(failure) if control || failure.kind == FailureKind::Closed => {
                        return state.set_up_failed(&session_id, &target, &failure);
                    }
                    Err(_) => {}
                }
                if gates(method) && held.fetch_sub(1, Ordering::SeqCst) == 1 {
                    state.resume(&session_id, &target);
                }
                if left.fetch_sub(1, Ordering::SeqCst) == 1 {
                    state.set_up_done(&session_id, &target, effects);
                }
            });
        }
    }

    fn resume(&mut self, session: &str, target: &str) {
        let (session_id, target) = (session.to_string(), target.to_string());
        self.then(
            session,
            "Runtime.runIfWaitingForDebugger",
            json!({}),
            move |state, result, _| {
                if let Err(failure) = result {
                    state.set_up_failed(&session_id, &target, &failure);
                }
            },
        );
    }

    fn set_up_step(
        &mut self,
        session: &str,
        target: &str,
        method: &str,
        result: &Value,
        effects: &mut Vec<Effect>,
    ) {
        let Some(page) = self.page_of(session) else {
            return;
        };
        match method {
            "Page.getFrameTree" => {
                let tree = &result["frameTree"];
                self.frame_tree(&page, session, tree);
                let url = tree["frame"]["url"].as_str().unwrap_or("");
                let main = self.sessions.get(session).map(|found| found.kind) == Some(Kind::Page);
                let empty = main && (url.is_empty() || url == ":");
                let Some(found) = self.pages.get_mut(&page) else {
                    return;
                };
                let frames = if main {
                    found.frame_ids()
                } else {
                    vec![target.to_string()]
                };
                if !empty {
                    if main {
                        found.committed = true;
                    }
                    if let Some(found) = self.sessions.get_mut(session) {
                        found.lifecycle = true;
                    }
                    self.report_ready(&page, effects);
                }
                for frame in frames {
                    self.tell(
                        session,
                        "Page.createIsolatedWorld",
                        json!({ "frameId": frame, "grantUniveralAccess": true, "worldName": WORLD }),
                    );
                }
            }
            // The events of an initial empty document have passed by now.
            "Page.setLifecycleEventsEnabled" => {
                if let Some(found) = self.sessions.get_mut(session) {
                    found.lifecycle = true;
                }
            }
            "Browser.getWindowForTarget" => self.size_window(session, target, result),
            _ => {}
        }
    }

    fn set_up_done(&mut self, session: &str, target: &str, effects: &mut Vec<Effect>) {
        let page = self
            .sessions
            .get(session)
            .filter(|found| found.kind == Kind::Page);
        if page.is_some() {
            if let Some(found) = self.pages.get_mut(target) {
                found.set_up = true;
            }
            self.report_ready(target, effects);
        }
    }

    fn set_up_failed(&mut self, session: &str, target: &str, failure: &Failure) {
        // A target that went away meanwhile needs nothing.
        if failure.kind == FailureKind::Closed || !self.sessions.contains_key(session) {
            return;
        }
        // Closing a frame is not possible, so its page goes.
        let close = self.page_of(session).filter(|_| {
            self.sessions
                .get(session)
                .is_some_and(|found| found.kind == Kind::Frame)
        });
        let close = close.unwrap_or_else(|| target.to_string());
        if let Some(found) = self.pages.get_mut(&close) {
            found.failed = Some(failure.message.clone());
        }
        self.tell("", "Target.closeTarget", json!({ "targetId": close }));
    }

    fn new_page(&mut self, session: &str, target: &str, context: &str, opener: Option<&str>) {
        let Some(options) = self
            .contexts
            .get(context)
            .map(|found| found.options.clone())
        else {
            return;
        };
        let (mut width, mut height) = (options.width, options.height);
        // A window opened with a size of its own gets that viewport.
        if let Some(features) = opener
            .and_then(|opener| self.window_features.get_mut(opener))
            .and_then(std::collections::VecDeque::pop_front)
            && let Some(size) = window_size(&features)
        {
            (width, height) = size;
        }
        self.pages.insert(
            target.to_string(),
            PageState::new(context, session, target, width, height),
        );
        self.page_order.push(target.to_string());
        self.set_up_frames(session, target);
    }

    /// The setup of a session that has frames: a page's, or that of a frame of another site.
    fn set_up_frames(&mut self, session: &str, target: &str) {
        let main = self.sessions.get(session).map(|found| found.kind) == Some(Kind::Page);
        let mut commands: Vec<Command> = vec![
            ("Page.enable", json!({})),
            ("Page.getFrameTree", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
            ("Runtime.enable", json!({})),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": "", "worldName": WORLD }),
            ),
        ];
        commands.extend(interception());
        commands.push(("Target.setAutoAttach", auto_attach()));
        if main {
            commands.push(("Browser.getWindowForTarget", json!({})));
            commands.push((
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
            ));
            if let Some(page) = self.pages.get(target) {
                commands.push((
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "mobile": false,
                        "width": page.width,
                        "height": page.height,
                        "screenWidth": page.width,
                        "screenHeight": page.height,
                        "deviceScaleFactor": 1,
                        "screenOrientation": { "angle": 0, "type": "landscapePrimary" }
                    }),
                ));
            }
        }
        if self.headless {
            let platform = if self.user_agent.contains("Windows") {
                "win"
            } else if self.user_agent.contains("Macintosh") {
                "mac"
            } else {
                "linux"
            };
            if let Ok(fonts) = ubume_json::parse(FONTS) {
                commands.push(("Page.setFontFamilies", fonts[platform].clone()));
            }
        }
        commands.push((
            "Emulation.setEmulatedMedia",
            json!({
                "media": "",
                "features": [
                    { "name": "prefers-color-scheme", "value": "light" },
                    { "name": "prefers-reduced-motion", "value": "no-preference" },
                    { "name": "forced-colors", "value": "none" },
                    { "name": "prefers-contrast", "value": "no-preference" }
                ]
            }),
        ));
        commands.push((
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": BLOCK_SERVICE_WORKERS, "runImmediately": true }),
        ));
        self.set_up(session, target, commands);
    }

    /// Gives the window the size of its viewport, and a visible one the browser's own parts
    /// around it.
    fn size_window(&mut self, session: &str, target: &str, window: &Value) {
        let Some((width, height)) = self.pages.get(target).map(|page| (page.width, page.height))
        else {
            return;
        };
        let (wider, taller) = if self.headless {
            (0, 0)
        } else if self.user_agent.contains("Windows") {
            (16, 88)
        } else if self.user_agent.contains("Macintosh") {
            (2, 80)
        } else {
            (8, 85)
        };
        self.tell(
            session,
            "Browser.setWindowBounds",
            json!({
                "windowId": window["windowId"],
                "bounds": { "width": width + wider, "height": height + taller }
            }),
        );
    }

    fn detached(&mut self, parent: &str, params: &Value, effects: &mut Vec<Effect>) {
        let session = params["sessionId"].as_str().unwrap_or("").to_string();
        self.fail_session(&session, "Target page has been closed", effects);
        let Some(found) = self.sessions.remove(&session) else {
            return;
        };
        let Some(target) = found.page else {
            return;
        };
        match found.kind {
            Kind::Page => {
                self.window_features.remove(&target);
                self.page_closed(&target, effects);
            }
            Kind::Frame => {
                let Some(page) = self.pages.get_mut(&target) else {
                    return;
                };
                forget_contexts(page, |of, _| of == session);
                let frame = found.target;
                if let Some(state) = page.frames.get_mut(&frame) {
                    state.session = None;
                    state.swapped = false;
                }
                // The parent may yet say that the frame came back to its own process: ask it
                // something, so that such news has arrived, before the frame is dropped.
                let attached = page.frames.get(&frame).map(|state| state.seq);
                self.then(parent, "Page.enable", json!({}), move |state, _, _| {
                    let back = state.sessions.values().any(|other| other.target == frame);
                    if let Some(page) = state.pages.get_mut(&target)
                        && !back
                        && page.frames.get(&frame).map(|state| state.seq) == attached
                        && page
                            .frames
                            .get(&frame)
                            .is_some_and(|state| state.main.is_none())
                    {
                        page.detach(&frame);
                    }
                });
            }
            Kind::Worker => {}
        }
    }
}

/// The size in the features of `window.open`, such as `width=300`.
fn window_size(features: &[String]) -> Option<(u32, u32)> {
    let side = |name: &str| {
        features.iter().find_map(|feature| {
            let digits: String = feature
                .strip_prefix(name)?
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse::<u32>().ok()
        })
    };
    Some((side("width=")?, side("height=")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_has_a_size_only_when_both_sides_are_given() {
        let features = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            window_size(&features(&["width=300", "height=200px", "popup"])),
            Some((300, 200))
        );
        assert_eq!(window_size(&features(&["width=300"])), None);
        assert_eq!(window_size(&features(&["width=x", "height=2"])), None);
    }

    #[test]
    fn only_a_refused_control_of_traffic_closes_a_target() {
        for [method, params] in [["Fetch.enable", "{}"], ["Target.setAutoAttach", "{}"]] {
            assert!(keeps_control(method, &json!(params)), "{method}");
        }
        assert!(keeps_control(
            "Page.addScriptToEvaluateOnNewDocument",
            &json!({ "source": BLOCK_SERVICE_WORKERS })
        ));
        for method in [
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.setFontFamilies",
            "Emulation.setFocusEmulationEnabled",
            "Network.enable",
            "Browser.getWindowForTarget",
        ] {
            assert!(!keeps_control(method, &json!({ "source": "" })), "{method}");
        }
    }

    #[test]
    fn every_platform_has_its_fonts() {
        let fonts = ubume_json::parse(FONTS).expect("JSON");
        for platform in ["linux", "mac", "win"] {
            assert!(fonts[platform]["fontFamilies"]["standard"].is_string());
        }
    }
}
