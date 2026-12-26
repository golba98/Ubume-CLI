//! Shared replay support for every panel's goldens: the frame comparison and a stand-in for
//! the part of Ink that sits between stdin and a component (the input parser with its 20 ms
//! Escape timer, focus loss on a bare Escape, and one draw per stdin chunk).
//!
//! A panel's test file takes it in with `mod panel_support;`.

// Each integration test compiles this module on its own and uses a different part of it.
#![allow(dead_code)]

use serde::Deserialize;
use ubume_layout::{Element, render_to_string};
use ubume_term::input::{InputParser, Key, parse_input};
use ubume_testkit::{Grid, Report};
use ubume_ui::theme::Theme;

/// A built-in theme by name.
pub fn theme(name: &str) -> &'static Theme {
    Theme::built_in(name).unwrap_or_else(|| panic!("unknown theme {name}"))
}

/// One recorded frame and the callbacks the component fired since the previous one.
#[derive(Debug, Deserialize)]
pub struct Recorded {
    pub frame: String,
    pub calls: Vec<serde_json::Value>,
}

/// One input step: a chunk written to stdin (or none), the wait after it, and what followed.
#[derive(Debug, Deserialize)]
pub struct StepFrame {
    pub write: Option<String>,
    pub wait: f64,
    pub frame: String,
    pub calls: Vec<serde_json::Value>,
}

/// Compares a drawn element with a frame the reference's Ink wrote: byte for byte when the
/// escape sequences agree, and otherwise cell for cell (character, colors and attributes).
pub fn check_frame(
    report: &mut Report,
    what: impl Fn() -> String,
    element: &Element,
    columns: usize,
    want: &str,
) {
    let got = render_to_string(element, columns);
    if got == want {
        report.check(&what, true, true);
        return;
    }
    let rows = want.split('\n').count().max(got.split('\n').count()) as u16;
    let got_grid = Grid::from_ansi(&got, columns as u16, rows);
    let want_grid = Grid::from_ansi(want, columns as u16, rows);
    let differences = got_grid.differences(&want_grid, 6);
    report.check(
        || {
            format!(
                "{}\n--- got\n{}\n--- want\n{}",
                what(),
                got_grid.text().join("\n"),
                want_grid.text().join("\n")
            )
        },
        differences,
        Vec::new(),
    );
}

/// A component driven through the stand-in for Ink.
pub trait Driven: Clone {
    /// A raw stdin chunk, before Ink parses it (components with raw stdin listeners).
    fn raw(&mut self, _chunk: &str, _now: f64) -> Vec<serde_json::Value> {
        Vec::new()
    }

    /// One parsed key. `rendered` is the component as last drawn; `focused` is whether its
    /// input handler was attached at that draw. The component may claim focus through
    /// `focus`.
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        now: f64,
    ) -> Vec<serde_json::Value>;

    /// Effects that run after a draw (focus claims, starting work); called after each chunk.
    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<serde_json::Value> {
        Vec::new()
    }

    /// The component's next timer, if any.
    fn deadline(&self) -> Option<f64> {
        None
    }

    /// Fires the timers due at `now`.
    fn fire(&mut self, _now: f64) -> Vec<serde_json::Value> {
        Vec::new()
    }
}

/// The stand-in for Ink's stdin handling and focus manager.
pub struct InkInput {
    parser: InputParser,
    pub now: f64,
    pub focused: bool,
}

impl InkInput {
    /// A focused component at time zero (autoFocus has run).
    pub fn new() -> InkInput {
        InkInput {
            parser: InputParser::new(),
            now: 0.0,
            focused: true,
        }
    }

    fn deliver<D: Driven>(
        &mut self,
        component: &mut D,
        events: Vec<String>,
    ) -> Vec<serde_json::Value> {
        let mut calls = Vec::new();
        if events.is_empty() {
            return calls;
        }
        let rendered = component.clone();
        let attached = self.focused;
        for text in events {
            let parsed = parse_input(&text);
            // Ink drops focus on a bare Escape before the handlers see it.
            if text == "\u{1b}" {
                self.focused = false;
            }
            calls.extend(component.key(
                &rendered,
                &parsed.input,
                &parsed.key,
                attached,
                &mut self.focused,
                self.now,
            ));
        }
        calls.extend(component.after_draw(&mut self.focused, self.now));
        calls
    }

    /// Writes one chunk (when given) at the current time, then lets `wait` milliseconds pass,
    /// firing the parser's Escape timer and the component's timers in time order.
    pub fn step<D: Driven>(
        &mut self,
        component: &mut D,
        write: Option<&str>,
        wait: f64,
    ) -> Vec<serde_json::Value> {
        let mut calls = Vec::new();
        if let Some(chunk) = write {
            calls.extend(component.raw(chunk, self.now));
            let events: Vec<String> = self
                .parser
                .push_text(chunk, self.now)
                .into_iter()
                .map(|event| event.text().to_string())
                .collect();
            calls.extend(self.deliver(component, events));
        }
        let target = self.now + wait;
        loop {
            let parser_due = self.parser.flush_deadline();
            let component_due = component.deadline();
            let next = match (parser_due, component_due) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            if next > target {
                break;
            }
            self.now = self.now.max(next);
            if parser_due.is_some_and(|due| due <= next)
                && let Some(event) = self.parser.flush_due(self.now)
            {
                let text = event.text().to_string();
                calls.extend(self.deliver(component, vec![text]));
                continue;
            }
            calls.extend(component.fire(self.now));
            let mut focus = self.focused;
            calls.extend(component.after_draw(&mut focus, self.now));
            self.focused = focus;
        }
        self.now = target;
        calls
    }
}
