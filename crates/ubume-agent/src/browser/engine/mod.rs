//! Chromium, driven over its DevTools protocol as Playwright drives it for
//! `bin/ubume-browser-backend.js`: what the tools need and nothing more. The protocol goes
//! over a pipe, so no other program can drive the browser, and Chromium's own sandbox is
//! always on. The behaviour follows Playwright (Apache-2.0, `playwright-core`).
//!
//! Every function blocks, and a [`Limit`] ends each of them. One thread reads the pipe and
//! keeps the picture of pages and frames up to date; callers wait for it to change.

mod actions;
mod args;
mod browser;
mod connection;
mod frames;
mod keys;
mod locator;
mod network;
mod page;
mod screenshot;
mod sys;
mod targets;
#[cfg(all(test, unix))]
mod tests;

use std::sync::Arc;
use std::time::Instant;

use ubume_core::{CancelToken, Host};

pub use args::launch_args;
pub use browser::{Browser, Context};
pub use locator::{Locator, Selector};
pub use page::{Frame, LoadState, Page};

/// When a call gives up.
#[derive(Clone, Copy)]
pub struct Limit<'a> {
    pub deadline: Instant,
    pub cancel: &'a CancelToken,
}

/// Why a call did not do what was asked. `message` keeps Chromium's own words
/// (`net::ERR_…`): the manager decides by them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Timeout,
    Cancelled,
    Closed,
    Failed,
}

impl Failure {
    fn new(kind: FailureKind, message: impl Into<String>) -> Failure {
        Failure {
            kind,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Failure {
        Failure::new(FailureKind::Failed, message)
    }

    fn closed(message: impl Into<String>) -> Failure {
        Failure::new(FailureKind::Closed, message)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// How to start Chromium.
pub struct Launch<'a> {
    pub host: &'a Host,
    pub executable: &'a str,
    pub headless: bool,
    /// Further switches, after the engine's own.
    pub args: &'a [String],
}

/// The proxy every request of a context goes through.
#[derive(Clone)]
pub struct ProxyAccess {
    /// Such as `http://127.0.0.1:4000`.
    pub url: String,
    pub username: String,
    pub password: String,
}

pub struct ContextOptions {
    pub width: u32,
    pub height: u32,
    pub proxy: ProxyAccess,
    /// Asked for every request before it is sent.
    pub allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Called from the reader thread: it must not block and must not call the engine back.
    pub events: Arc<dyn Fn(PageEvent) + Send + Sync>,
}

#[derive(Clone)]
pub enum PageEvent {
    Opened(Page),
    Navigated(Page),
    Crashed(Page),
    Closed(Page),
}
