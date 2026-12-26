//! Answers Ubume over standard input and output, with the harness bridge's messages.
//! Reference: `bin/ubume-local-harness-bridge.js`.
//!
//! Ubume sends `initialize`, `session/open`, `session/prompt`, `session/flush`,
//! `session/cancel`, `session/close` and `shutdown`, and is asked `tool/policy` and
//! `approval/request`. Events are shortened by [`projection`] before they are sent.

mod link;
mod meter;
pub mod projection;
mod sessions;
mod sys;

use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ubume_core::http::SystemHttp;
use ubume_core::perf::resident_memory;
use ubume_core::provider_runtime::local_harness::runtime::transport::{
    HarnessTransport, LineTransport,
};
use ubume_core::{Host, Latch, SystemClock};
use ubume_json::json;

use crate::config::RuntimeConfig;
use crate::model::LocalModel;
use crate::runtime::{Connections, Runtime};
use crate::tools::read_image::StoredImages;
use link::Link;
use meter::Meter;
use sessions::Sessions;

/// The process ends itself with this code when it uses too much memory.
const MEMORY_EXIT_CODE: u8 = 85;

/// The process ends itself with this code when Ubume stops reading what it sends.
const OUTPUT_EXIT_CODE: u8 = 86;

/// How much may wait to be read by Ubume.
const MAX_PENDING_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// How often the memory in use is checked and reported.
const WATCH_INTERVAL: Duration = Duration::from_millis(500);

/// How long the answer to `shutdown` may take to be read.
const LAST_WRITE: Duration = Duration::from_secs(1);

/// How long an answer takes at most to reach the writer once it has been decided.
const SETTLE: Duration = Duration::from_millis(50);

/// How long everything may take to stop once the system has asked for the end.
const SIGNAL_LIMIT: Duration = Duration::from_secs(5);

/// Serves Ubume until it asks for the end or closes the input.
pub fn run() -> ExitCode {
    let host = Host::current();
    let config = match RuntimeConfig::from_env(&host.env) {
        Ok(config) => config,
        Err(problem) => {
            eprintln!("Ubume's local runtime cannot start: {problem}.");
            return ExitCode::FAILURE;
        }
    };
    let program = match std::env::current_exe() {
        Ok(program) => program.to_string_lossy().into_owned(),
        Err(error) => {
            eprintln!(
                "Ubume's local runtime cannot start: it does not know its own path: {error}."
            );
            return ExitCode::FAILURE;
        }
    };
    let transport = LineTransport::new(std::io::stdout());
    let link = Arc::new(Link::new(Arc::new(Arc::clone(&transport))));
    let model = LocalModel::new(
        config.model.clone(),
        Arc::new(SystemHttp),
        Arc::new(StoredImages::new(&host, &config.home)),
    );
    let meter = Arc::new(Meter::new(
        Arc::new(model),
        Arc::clone(&link),
        config.model.streaming,
    ));
    let max_rss_bytes = config.max_rss_bytes;
    let cwd = host.cwd.clone();
    let connections = Connections {
        front: Arc::clone(&link) as Arc<_>,
        person: Arc::clone(&link) as Arc<_>,
        model: Arc::clone(&meter) as Arc<_>,
    };
    let runtime = Runtime::new(host, config, connections, Arc::new(SystemClock), program);
    let swept = Arc::clone(&runtime);
    // Nothing waits for it, and nothing is lost when it is cut short.
    std::thread::spawn(move || swept.sweep_spills());
    let sessions = Arc::new(Sessions::new(runtime, link, meter, &cwd));
    let ended = transport.input_ended();
    let shutdown = Latch::new();
    let (served, asked) = (Arc::clone(&sessions), shutdown.clone());
    transport.on_request_then(Arc::new(move |method, params, place| {
        let answer = served.answer(&method, &params, &place)?;
        if method == "shutdown" {
            asked.set();
        }
        Ok(answer)
    }));
    // Whichever comes first: the request to end, the end of the input, or a signal.
    let stop = Latch::new();
    for reason in [&shutdown, &ended] {
        let stop = stop.clone();
        reason.on_set(move || stop.set());
    }
    let signalled = Arc::new(OnceLock::new());
    let (first, asked) = (Arc::clone(&signalled), stop.clone());
    let watched = sys::on_end_signal(move |code| {
        if first.set(code).is_err() {
            // Asked again: at once.
            std::process::exit(code.into());
        }
        asked.set();
        std::thread::spawn(move || {
            std::thread::sleep(SIGNAL_LIMIT);
            std::process::exit(code.into());
        });
    });
    if let Err(error) = watched {
        eprintln!("Ubume's local runtime cannot watch for signals: {error}.");
    }
    transport.start(std::io::stdin());
    while !stop.wait_timeout(WATCH_INTERVAL) {
        if transport.unwritten_bytes() > MAX_PENDING_OUTPUT_BYTES {
            eprintln!("Ubume Local Harness output safety buffer exceeded.");
            return ExitCode::from(OUTPUT_EXIT_CODE);
        }
        if let Some(bytes) = resident_memory() {
            if bytes >= max_rss_bytes {
                eprintln!("Ubume Local Harness RAM safety limit reached.");
                return ExitCode::from(MEMORY_EXIT_CODE);
            }
            transport.notify("harness.memory", json!({ "rssBytes": bytes }));
        }
    }
    // Ubume may be gone without having asked for the end.
    sessions.shutdown();
    if let Some(code) = signalled.get() {
        return ExitCode::from(*code);
    }
    // The answer to `shutdown` is written by another thread.
    let started = Instant::now();
    while started.elapsed() < LAST_WRITE && !ended.is_set() {
        std::thread::sleep(Duration::from_millis(5));
        if transport.unwritten_bytes() == 0 && started.elapsed() > SETTLE {
            break;
        }
    }
    ExitCode::SUCCESS
}
