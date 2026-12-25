//! Where terminal title diagnostics go: on when `UBUME_DEBUG_TERMINAL_TITLE` is set to anything
//! but the empty string, written to `UBUME_TERMINAL_TITLE_DEBUG_FILE`, else
//! `UBUME_RENDER_DEBUG_FILE`, else the render log, as `{ts, pid, lifecycleState, event, ...}`
//! with `ts` in epoch milliseconds.

use std::sync::Arc;

use ubume_json::{Object, Value};

use super::record::{Timebase, append_debug_text, json_line, number, spread};
use crate::host::Host;
use crate::path::Flavor;
use crate::workspace::app_data::resolve_ubume_debug_log_path;

/// The terminal title diagnostic log of one process.
pub struct TerminalTitleLog {
    timebase: Arc<Timebase>,
    path: Option<String>,
    flavor: Flavor,
}

impl TerminalTitleLog {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> TerminalTitleLog {
        let env = &host.env;
        TerminalTitleLog {
            timebase,
            path: env.is_truthy("UBUME_DEBUG_TERMINAL_TITLE").then(|| {
                env.get_trimmed("UBUME_TERMINAL_TITLE_DEBUG_FILE")
                    .or_else(|| env.get_trimmed("UBUME_RENDER_DEBUG_FILE"))
                    .map_or_else(|| resolve_ubume_debug_log_path(host), str::to_string)
            }),
            flavor: host.flavor(),
        }
    }

    /// Whether title diagnostics are written.
    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    /// Writes `event` with `fields`. The `lifecycleState` field, which the title code always
    /// supplies, is placed before the event as the record format has it; `unknown` when absent.
    pub fn write(&self, event: &str, mut fields: Object) {
        let Some(path) = &self.path else {
            return;
        };
        let lifecycle = fields
            .shift_remove("lifecycleState")
            .unwrap_or_else(|| Value::from("unknown"));
        let mut record = Object::new();
        record.insert("ts".into(), number(self.timebase.now_ms()));
        record.insert("pid".into(), Value::from(self.timebase.pid()));
        record.insert("lifecycleState".into(), lifecycle);
        record.insert("event".into(), Value::from(event));
        spread(&mut record, fields);
        append_debug_text(path, &json_line(record), true, self.flavor);
    }
}
