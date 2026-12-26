//! Opt-in phase timing for `ubume exec` (`--timing`, `--benchmark-diagnostics`, or
//! `UBUME_EXEC_TIMING=1`).
//!
//! Each mark writes one `[ubume exec timing] phase=… elapsed_ms=… delta_ms=…` line to stderr.
//! The format matches the launcher's own marks, so a single benchmark log shows launcher and
//! runner phases on one timeline when the launcher passes `UBUME_EXEC_TIMING_EPOCH_MS`.
//! Benchmark tooling parses these lines, so the format is stable.

use std::sync::{Arc, Mutex};

use ubume_json::Value;
use ubume_text::js;

use crate::clock::{Clock, Millis};
use crate::headless::command_result::OutputStream;

/// One field value of a timing mark.
#[derive(Debug, Clone, PartialEq)]
pub enum TimingValue {
    /// Written JSON-quoted, so it stays one token.
    Text(String),
    /// Written as JavaScript writes a number.
    Number(f64),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
    /// Written as a JSON array of strings.
    List(Vec<String>),
}

impl TimingValue {
    /// The value as it follows `key=` on the line.
    fn serialize(&self) -> String {
        match self {
            TimingValue::Text(text) => ubume_json::stringify(&Value::String(text.clone())),
            TimingValue::Number(number) => js::number_to_string(*number),
            TimingValue::Bool(flag) => flag.to_string(),
            TimingValue::Null => "null".to_string(),
            TimingValue::List(items) => ubume_json::stringify(&Value::Array(
                items.iter().cloned().map(Value::String).collect(),
            )),
        }
    }
}

impl From<&str> for TimingValue {
    fn from(text: &str) -> TimingValue {
        TimingValue::Text(text.to_string())
    }
}

impl From<String> for TimingValue {
    fn from(text: String) -> TimingValue {
        TimingValue::Text(text)
    }
}

impl From<f64> for TimingValue {
    fn from(number: f64) -> TimingValue {
        TimingValue::Number(number)
    }
}

impl From<bool> for TimingValue {
    fn from(flag: bool) -> TimingValue {
        TimingValue::Bool(flag)
    }
}

impl From<Vec<String>> for TimingValue {
    fn from(items: Vec<String>) -> TimingValue {
        TimingValue::List(items)
    }
}

/// The fields in the order a JavaScript object holding them lists its keys: integer-like keys
/// first in numeric order, then the rest as given. A repeated key keeps its first place and
/// its last value.
fn object_order<'a>(fields: &'a [(&'a str, TimingValue)]) -> Vec<(&'a str, &'a TimingValue)> {
    let mut ordered: Vec<(&str, &TimingValue)> = Vec::new();
    for (key, value) in fields {
        match ordered.iter_mut().find(|(seen, _)| seen == key) {
            Some(entry) => entry.1 = value,
            None => ordered.push((key, value)),
        }
    }
    let (mut indexed, named): (Vec<_>, Vec<_>) = ordered
        .into_iter()
        .partition(|(key, _)| ubume_json::is_array_index_key(key));
    indexed.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(u64::MAX));
    indexed.extend(named);
    indexed
}

/// A timing sink. When it is disabled, [`HeadlessExecTiming::mark`] does nothing.
pub struct HeadlessExecTiming {
    enabled: bool,
    stderr: OutputStream,
    clock: Arc<dyn Clock>,
    start_time_ms: Millis,
    previous_elapsed_ms: Mutex<Millis>,
}

impl std::fmt::Debug for HeadlessExecTiming {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeadlessExecTiming")
            .field("enabled", &self.enabled)
            .field("start_time_ms", &self.start_time_ms)
            .finish_non_exhaustive()
    }
}

impl HeadlessExecTiming {
    /// A timing sink writing to `stderr`, measuring from `start_time_ms` (the launcher's spawn
    /// time, so elapsed times cover the whole process) or else from now.
    pub fn new(
        enabled: bool,
        stderr: OutputStream,
        start_time_ms: Option<Millis>,
        clock: Arc<dyn Clock>,
    ) -> HeadlessExecTiming {
        let start_time_ms = start_time_ms.unwrap_or_else(|| clock.now_ms());
        HeadlessExecTiming {
            enabled,
            stderr,
            clock,
            start_time_ms,
            previous_elapsed_ms: Mutex::new(0.0),
        }
    }

    /// Whether marks are written.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Records a phase. String and list fields are JSON-quoted so values stay one token.
    pub fn mark(&self, phase: &str, fields: &[(&str, TimingValue)]) {
        if !self.enabled {
            return;
        }
        let elapsed_ms = self.clock.now_ms() - self.start_time_ms;
        let delta_ms = {
            let mut previous = self
                .previous_elapsed_ms
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let delta = elapsed_ms - *previous;
            *previous = elapsed_ms;
            delta
        };
        let formatted_fields = object_order(fields)
            .into_iter()
            .map(|(key, value)| format!("{key}={}", value.serialize()))
            .collect::<Vec<_>>()
            .join(" ");
        let suffix = if formatted_fields.is_empty() {
            String::new()
        } else {
            format!(" {formatted_fields}")
        };
        self.stderr.write(&format!(
            "[ubume exec timing] phase={phase} elapsed_ms={} delta_ms={}{suffix}\n",
            js::number_to_string(elapsed_ms),
            js::number_to_string(delta_ms),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use std::time::Duration;

    #[test]
    fn disabled_sinks_write_nothing() {
        let (stream, captured) = OutputStream::capture();
        let timing = HeadlessExecTiming::new(false, stream, None, Arc::new(ManualClock::new(5.0)));
        timing.mark("start", &[("a", TimingValue::Null)]);
        assert!(!timing.enabled());
        assert_eq!(captured.text(), "");
    }

    #[test]
    fn marks_measure_from_the_epoch_and_the_previous_mark() {
        let (stream, captured) = OutputStream::capture();
        let clock = Arc::new(ManualClock::new(1_000.0));
        let timing = HeadlessExecTiming::new(true, stream, Some(900.0), clock.clone());
        timing.mark("a", &[]);
        clock.advance(Duration::from_millis(25));
        timing.mark(
            "b",
            &[
                ("name", "x y".into()),
                ("2", TimingValue::Bool(true)),
                ("list", vec!["p".to_string()].into()),
                ("1", 1.5.into()),
            ],
        );
        assert_eq!(
            captured.text(),
            "[ubume exec timing] phase=a elapsed_ms=100 delta_ms=100\n\
             [ubume exec timing] phase=b elapsed_ms=125 delta_ms=25 1=1.5 2=true name=\"x y\" list=[\"p\"]\n"
        );
    }
}
