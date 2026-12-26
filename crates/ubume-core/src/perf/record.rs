//! What every diagnostic channel shares: the process's clocks and id, and appending JSON lines
//! to a file with every failure ignored.

use std::io::Write;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ubume_json::{Object, Value};

use crate::clock::{Clock, Millis};
use crate::path::Flavor;

/// The process facts diagnostic records carry: its id, when it started on the wall clock, and
/// where its high-resolution counter starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessStamp {
    /// The process id written as `pid`.
    pub pid: u32,
    /// Epoch milliseconds, with a fraction, at which the process's monotonic time starts: what
    /// `performance.timeOrigin` gives.
    pub time_origin_ms: f64,
    /// The `monoNs` value at that moment.
    pub mono_base_ns: u64,
}

impl ProcessStamp {
    /// This process, with its time origin taken now. Call it at the very start of `main`.
    pub fn current() -> ProcessStamp {
        let time_origin_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_nanos() as f64 / 1e6);
        ProcessStamp {
            pid: std::process::id(),
            time_origin_ms,
            mono_base_ns: 0,
        }
    }
}

/// The clocks diagnostic records read, all driven by one [`Clock`] from one starting instant.
pub(crate) struct Timebase {
    clock: Arc<dyn Clock>,
    start: Instant,
    stamp: ProcessStamp,
}

impl Timebase {
    pub(crate) fn new(clock: Arc<dyn Clock>, stamp: ProcessStamp) -> Timebase {
        let start = clock.instant();
        Timebase {
            clock,
            start,
            stamp,
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.stamp.pid
    }

    pub(crate) fn time_origin_ms(&self) -> f64 {
        self.stamp.time_origin_ms
    }

    pub(crate) fn instant(&self) -> Instant {
        self.clock.instant()
    }

    /// Nanoseconds since the start.
    fn elapsed_ns(&self) -> u128 {
        self.clock
            .instant()
            .saturating_duration_since(self.start)
            .as_nanos()
    }

    /// `Date.now()`.
    pub(crate) fn now_ms(&self) -> Millis {
        self.clock.now_ms()
    }

    /// `new Date().toISOString()`; `None` where JavaScript would throw.
    pub(crate) fn iso_now(&self) -> Option<String> {
        crate::time::to_iso_string(self.clock.now_ms())
    }

    /// `performance.now()`: milliseconds since the start, with a fraction.
    pub(crate) fn perf_now(&self) -> f64 {
        self.elapsed_ns() as f64 / 1e6
    }

    /// `performance.timeOrigin + performance.now()`.
    pub(crate) fn epoch_ms(&self) -> f64 {
        self.stamp.time_origin_ms + self.perf_now()
    }

    /// `process.hrtime.bigint().toString()`.
    pub(crate) fn mono_ns(&self) -> String {
        (u128::from(self.stamp.mono_base_ns) + self.elapsed_ns()).to_string()
    }
}

/// Puts every field of `fields` into `target` the way an object spread does: a key already
/// present keeps its place and takes the new value.
pub(crate) fn spread(target: &mut Object, fields: Object) {
    for (key, value) in fields {
        target.insert(key, value);
    }
}

/// Orders the keys of every object in `value` as JavaScript holds them.
pub(crate) fn js_order_deep(value: &mut Value) {
    match value {
        Value::Object(map) => {
            ubume_json::js_key_order(map);
            for child in map.values_mut() {
                js_order_deep(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(js_order_deep),
        _ => {}
    }
}

/// `JSON.stringify(record) + "\n"`.
pub(crate) fn json_line(record: Object) -> String {
    let mut value = Value::Object(record);
    js_order_deep(&mut value);
    let mut line = ubume_json::stringify(&value);
    line.push('\n');
    line
}

/// Appends `text` to the file at `path`, creating the file, and first its folder when
/// `create_parent` is set. A file is created readable by its owner only (`0o600`) and a folder
/// accessible by its owner only (`0o700`), less the umask; existing ones keep their bits.
/// Every failure is ignored: diagnostics never affect the app.
pub fn append_debug_text(path: &str, text: &str, create_parent: bool, flavor: Flavor) {
    if create_parent {
        let parent = flavor.dirname(path);
        if super::sys::create_dir_all_private(std::path::Path::new(parent)).is_err() {
            return;
        }
    }
    if let Ok(mut file) = super::sys::open_private_append(std::path::Path::new(path)) {
        let _ = file.write_all(text.as_bytes());
    }
}

/// Appends `text` to the trace file the user named for a benchmark or resize trace. The
/// reference creates these two with the default permissions, unlike its debug logs.
pub(crate) fn append_trace_text(path: &str, text: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
    {
        let _ = file.write_all(text.as_bytes());
    }
}

/// A number field as JavaScript writes it: a value that is not finite becomes `null`.
pub(crate) fn number(value: f64) -> Value {
    Value::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use std::time::Duration;

    #[test]
    fn the_clocks_move_together_from_the_stamp() {
        let clock = ManualClock::new(1_000.0);
        let timebase = Timebase::new(
            Arc::new(clock.clone()),
            ProcessStamp {
                pid: 7,
                time_origin_ms: 500.25,
                mono_base_ns: 10,
            },
        );
        clock.advance(Duration::from_millis(3));
        assert_eq!(timebase.now_ms(), 1_003.0);
        assert_eq!(timebase.perf_now(), 3.0);
        assert_eq!(timebase.epoch_ms(), 503.25);
        assert_eq!(timebase.mono_ns(), "3000010");
        assert_eq!(
            timebase.iso_now().as_deref(),
            Some("1970-01-01T00:00:01.003Z")
        );
    }

    #[test]
    fn a_spread_keeps_the_place_of_a_key_it_overrides() {
        let mut target = Object::new();
        target.insert("ts".into(), 1.into());
        target.insert("event".into(), "a".into());
        let mut fields = Object::new();
        fields.insert("extra".into(), true.into());
        fields.insert("ts".into(), "x".into());
        spread(&mut target, fields);
        fields = Object::new();
        fields.insert("7".into(), Value::Null);
        spread(&mut target, fields);
        assert_eq!(
            json_line(target),
            "{\"7\":null,\"ts\":\"x\",\"event\":\"a\",\"extra\":true}\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn debug_logs_are_private_and_named_trace_files_keep_the_default_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name).display().to_string();
        let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        // What the umask leaves of the default bits on this machine.
        std::fs::write(file("plain"), "").unwrap();
        append_debug_text(&file("debug"), "line\n", false, Flavor::Posix);
        append_trace_text(&file("trace"), "line\n");
        append_trace_text(&file("trace"), "more\n");
        assert_eq!(mode(&file("debug")) & 0o077, 0);
        assert_eq!(mode(&file("trace")), mode(&file("plain")));
        assert_eq!(
            std::fs::read_to_string(file("trace")).unwrap(),
            "line\nmore\n"
        );
    }

    #[test]
    fn a_failed_write_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "x").unwrap();
        let inside = format!("{}/child/log", blocked.display());
        append_debug_text(&inside, "line\n", true, Flavor::Posix);
        append_debug_text(
            &dir.path().display().to_string(),
            "line\n",
            false,
            Flavor::Posix,
        );
        assert_eq!(std::fs::read_to_string(&blocked).unwrap(), "x");
    }
}
