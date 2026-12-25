//! Opt-in diagnostics.
//!
//! Each [`Channel`] is off until the entry point installs a sink for it, which it does only
//! when the channel's environment variable asks for it. A disabled channel costs one atomic
//! load: the fields of a record are built only when someone is listening, so call sites can
//! stay in hot paths.
//!
//! The entry point calls [`install_from_host`] once. It reads every channel's switch and file
//! from the host, keeps them in a [`Diagnostics`] value and routes [`trace`] to it; the modules
//! below also offer each channel's own calls, which act on the installed [`Diagnostics`] and do
//! nothing when none is installed. Nothing here reads the process environment after install,
//! and no failure to write ever reaches the app.
//!
//! How [`trace`] maps onto the channels:
//!
//! | Channel | Event | Written by |
//! |---|---|---|
//! | `Input`, `LocalStream`, `UpdateCheck`, `ModelState` | the event | [`debug_log::DebugLog`] |
//! | `Render` | `terminalWrite` with `stream`, `source` and `chunk` (or only `bytes`) | [`render_debug::RenderDebug::trace_terminal_write`] |
//! | `Render` | `<channel>.<event>`, or a plain name for the `render` channel | [`render_debug::RenderDebug::trace_event`] |
//! | `Resize` | the stage | [`resize_trace::ResizeTrace::trace`] |
//! | `Startup` | the stage | [`bench_trace::BenchTrace::startup_mark`] |
//! | `Stream` | `frame` with a `frame` text, or a stage with a `text` | [`bench_trace::BenchTrace`] |
//! | `Profile` | a mark label | [`profiler::Profiler::mark`] |
//! | `TerminalTitle` | the event | [`terminal_title_log::TerminalTitleLog`] |

/// Startup, streaming and memory benchmark traces.
pub mod bench_trace;
/// Input, Local stream, update-check and model-state records.
pub mod debug_log;
/// Prompt and run phase timings and the session performance report.
pub mod profiler;
mod record;
/// Render counts, lifecycle traces and frame diagnostics.
pub mod render_debug;
/// The resize profile.
pub mod resize_trace;
mod sys;
/// Terminal title records.
pub mod terminal_title_log;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use ubume_json::{Object, Value};

use crate::clock::{Clock, SystemClock};
use crate::host::Host;

pub use record::{ProcessStamp, append_debug_text};

/// The resident memory of this process in bytes, where the system tells.
pub fn resident_memory() -> Option<u64> {
    sys::resident_memory()
}

/// A stream of diagnostic records with its own switch and output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// Keys, pastes and raw input handling.
    Input,
    /// The local provider's stream.
    LocalStream,
    /// Update checks.
    UpdateCheck,
    /// Model selection and discovery state.
    ModelState,
    /// Rendering: frames, lifecycle and state transitions, flushes and terminal writes.
    Render,
    /// Terminal resizes.
    Resize,
    /// Startup stages.
    Startup,
    /// Streaming stages, for benchmarks.
    Stream,
    /// Prompt and run phase timings.
    Profile,
    /// What was written to the terminal title, and why.
    TerminalTitle,
}

impl Channel {
    /// Every channel, in declaration order.
    pub const ALL: [Channel; 10] = [
        Channel::Input,
        Channel::LocalStream,
        Channel::UpdateCheck,
        Channel::ModelState,
        Channel::Render,
        Channel::Resize,
        Channel::Startup,
        Channel::Stream,
        Channel::Profile,
        Channel::TerminalTitle,
    ];

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// Receives the records of the enabled channels.
pub type Sink = dyn Fn(Channel, &str, Object) + Send + Sync;

static ENABLED: AtomicU32 = AtomicU32::new(0);
static SINK: RwLock<Option<Arc<Sink>>> = RwLock::new(None);
static INSTALLED: RwLock<Option<Arc<Diagnostics>>> = RwLock::new(None);

fn channel_bits(channels: &[Channel]) -> u32 {
    channels
        .iter()
        .fold(0, |bits, channel| bits | channel.bit())
}

/// Sends the records of `channels` to `sink` and turns every other channel off.
pub fn install(channels: &[Channel], sink: Arc<Sink>) {
    *SINK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
    ENABLED.store(channel_bits(channels), Ordering::SeqCst);
}

/// Turns every channel off and drops the sink and the installed [`Diagnostics`].
pub fn uninstall() {
    ENABLED.store(0, Ordering::SeqCst);
    *SINK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    *INSTALLED
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// Whether records on `channel` are being collected.
pub fn enabled(channel: Channel) -> bool {
    ENABLED.load(Ordering::Relaxed) & channel.bit() != 0
}

/// Records `event` on `channel`. `fields` runs only when the channel is enabled.
pub fn trace(channel: Channel, event: &str, fields: impl FnOnce() -> Object) {
    if !enabled(channel) {
        return;
    }
    let sink = SINK
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some(sink) = sink {
        sink(channel, event, fields());
    }
}

/// Every diagnostic channel of one process: what is on, where it goes, and the counters and
/// held records.
pub struct Diagnostics {
    /// Input, Local stream, update-check and model-state records.
    pub debug: debug_log::DebugLog,
    /// Render counts, lifecycle and frame records.
    pub render: render_debug::RenderDebug,
    /// Startup and streaming benchmark traces.
    pub bench: bench_trace::BenchTrace,
    /// The resize profile.
    pub resize: resize_trace::ResizeTrace,
    /// Prompt and run phase timings.
    pub profiler: profiler::Profiler,
    /// Terminal title records.
    pub title: terminal_title_log::TerminalTitleLog,
}

fn text_field<'a>(fields: &'a Object, name: &str) -> Option<&'a str> {
    fields.get(name).and_then(Value::as_str)
}

impl Diagnostics {
    /// Reads every channel's switch and destination from `host`. `clock` drives every
    /// timestamp; `stamp` gives the process id and time origin records carry.
    pub fn new(host: &Host, clock: Arc<dyn Clock>, stamp: ProcessStamp) -> Diagnostics {
        let timebase = Arc::new(record::Timebase::new(clock, stamp));
        Diagnostics {
            debug: debug_log::DebugLog::new(host, Arc::clone(&timebase)),
            render: render_debug::RenderDebug::new(host, Arc::clone(&timebase)),
            bench: bench_trace::BenchTrace::new(host, Arc::clone(&timebase)),
            resize: resize_trace::ResizeTrace::new(host, Arc::clone(&timebase)),
            profiler: profiler::Profiler::new(host, Arc::clone(&timebase)),
            title: terminal_title_log::TerminalTitleLog::new(host, timebase),
        }
    }

    /// The channels that can write anything.
    pub fn channels(&self) -> Vec<Channel> {
        Channel::ALL
            .into_iter()
            .filter(|channel| match channel {
                Channel::Input => self.debug.input_enabled(),
                Channel::LocalStream => self.debug.local_stream_enabled(),
                Channel::UpdateCheck => self.debug.update_check_enabled(),
                Channel::ModelState => self.debug.model_state_enabled(),
                Channel::Render => self.render.flags().any(),
                Channel::Resize => self.resize.enabled(),
                Channel::Startup => self.bench.startup_trace_enabled(),
                Channel::Stream => self.bench.stream_trace_enabled(),
                Channel::Profile => self.profiler.enabled(),
                Channel::TerminalTitle => self.title.enabled(),
            })
            .collect()
    }

    /// Routes one [`trace`] record to its channel.
    pub fn record(&self, channel: Channel, event: &str, mut fields: Object) {
        match channel {
            Channel::Input => self.debug.trace_input_debug(event, fields),
            Channel::LocalStream => self.debug.trace_local_stream(event, fields),
            Channel::UpdateCheck => self.debug.trace_update_check(event, fields),
            Channel::ModelState => self.debug.trace_model_state_debug(event, fields),
            Channel::Render if event == "terminalWrite" => {
                let stream = text_field(&fields, "stream")
                    .unwrap_or("stdout")
                    .to_string();
                let source = text_field(&fields, "source").unwrap_or("").to_string();
                match fields.remove("chunk") {
                    Some(Value::String(chunk)) => {
                        self.render.trace_terminal_write(&stream, &source, &chunk);
                    }
                    _ => {
                        let bytes = fields.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                        self.render
                            .trace_terminal_write_size(&stream, &source, bytes);
                    }
                }
            }
            Channel::Render => match event.split_once('.') {
                Some((name, event)) => self.render.trace_event(name, event, fields),
                None => self.render.trace_event("render", event, fields),
            },
            Channel::Resize => self.resize.trace(event, Some(fields)),
            Channel::Startup => self.bench.startup_mark(event, Some(fields)),
            Channel::Stream if event == "frame" => {
                self.bench
                    .trace_frame_tokens(text_field(&fields, "frame").unwrap_or(""));
            }
            Channel::Stream => self.bench.stream_mark(event, text_field(&fields, "text")),
            Channel::Profile => self.profiler.mark(event),
            Channel::TerminalTitle => self.title.write(event, fields),
        }
    }

    /// Writes every held benchmark and resize record. The app calls it at exit.
    pub fn flush(&self) {
        self.resize.flush();
        self.bench.flush();
    }

    /// Does the periodic work that is due: resize samples and the writing of held records.
    pub fn poll(&self) {
        self.resize.poll();
        self.bench.poll();
    }

    /// When [`Diagnostics::poll`] next has work, if ever.
    pub fn next_deadline(&self) -> Option<Instant> {
        match (self.resize.next_deadline(), self.bench.next_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Makes `diagnostics` the process's diagnostics: [`trace`] and the channel calls of the
/// modules below now reach it.
pub fn install_diagnostics(diagnostics: Arc<Diagnostics>) {
    let channels = diagnostics.channels();
    *INSTALLED
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&diagnostics));
    install(
        &channels,
        Arc::new(move |channel, event: &str, fields| diagnostics.record(channel, event, fields)),
    );
}

/// Reads the diagnostic switches from `host`, with this process's clock and id, and installs
/// them. Call it once at startup, before anything is traced.
pub fn install_from_host(host: &Host) -> Arc<Diagnostics> {
    let diagnostics = Arc::new(Diagnostics::new(
        host,
        Arc::new(SystemClock),
        ProcessStamp::current(),
    ));
    install_diagnostics(Arc::clone(&diagnostics));
    diagnostics
}

/// The installed diagnostics, if any.
pub fn installed() -> Option<Arc<Diagnostics>> {
    INSTALLED
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The installed diagnostics when `channel` is on.
fn installed_for(channel: Channel) -> Option<Arc<Diagnostics>> {
    if enabled(channel) { installed() } else { None }
}

/// Recomputes which channels are on, after the render flags were read again.
fn refresh_channels() {
    if let Some(diagnostics) = installed() {
        ENABLED.store(channel_bits(&diagnostics.channels()), Ordering::SeqCst);
    }
}

/// Writes every held benchmark and resize record of the installed diagnostics. The app calls
/// it at exit.
pub fn flush() {
    if let Some(diagnostics) = installed() {
        diagnostics.flush();
    }
}

/// Does the periodic work of the installed diagnostics that is due. Call it from the app's
/// loop, at least by [`next_deadline`].
pub fn poll() {
    if let Some(diagnostics) = installed() {
        diagnostics.poll();
    }
}

/// When [`poll`] next has work, if ever.
pub fn next_deadline() -> Option<Instant> {
    installed().and_then(|diagnostics| diagnostics.next_deadline())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_disabled_channel_never_builds_its_fields() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        install(
            &[Channel::Resize],
            Arc::new(move |channel, event: &str, fields: Object| {
                collected
                    .lock()
                    .unwrap()
                    .push((channel, event.to_string(), fields.len()));
            }),
        );
        assert!(enabled(Channel::Resize));
        assert!(!enabled(Channel::Input));
        trace(Channel::Input, "key", || {
            panic!("fields of a disabled channel were built")
        });
        trace(Channel::Resize, "settled", || {
            let mut fields = Object::new();
            fields.insert("columns".to_string(), 80.into());
            fields
        });
        uninstall();
        trace(Channel::Resize, "ignored", || {
            panic!("fields were built after uninstalling")
        });
        assert_eq!(
            *seen.lock().unwrap(),
            [(Channel::Resize, "settled".to_string(), 1)]
        );
    }
}
