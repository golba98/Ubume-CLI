//! Short-lived signals derived from raw stdin chunks, for sequences the parsed keys cannot
//! report reliably on every terminal: mouse reports arrive split into printable fragments
//! (`[<0;26;24M`), and some modified keys are not recognised by every parser.
//!
//! A component feeds every raw chunk to [`RawStdinSignals::on_raw_chunk`] before it handles
//! the parsed keys of that chunk. A chunk that matches a signal opens a hold window; while it
//! is open the component can swallow the mangled keys the chunk produced (mouse) or treat them
//! as the intended shortcut and [`consume`](RawStdinSignals::consume) the signal so it fires
//! once. A port of the reference's `rawStdinSignals.ts`, with the hold timers turned into
//! deadlines checked against the caller's clock.

/// Whether a raw chunk holds an SGR (`ESC [ < b ; x ; y M` or `m`) or legacy X10 (`ESC [ M`)
/// mouse report.
pub fn is_mouse_report_sequence(raw: &str) -> bool {
    raw.contains("\u{1b}[M")
        || raw
            .match_indices("\u{1b}[<")
            .any(|(at, _)| is_sgr_mouse(&raw[at + 3..]))
}

/// `digits ; digits ; digits` then `M` or `m`, at the start of `rest`.
fn is_sgr_mouse(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let mut index = 0;
    for field in 0..3 {
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return false;
        }
        let expected: &[u8] = if field < 2 { b";" } else { b"Mm" };
        match bytes.get(index) {
            Some(byte) if expected.contains(byte) => index += 1,
            _ => return false,
        }
    }
    true
}

/// How a signal is recognised in a raw chunk and how long it stays active.
#[derive(Debug, Clone, Copy)]
pub struct RawStdinSignalSpec {
    /// Whether a raw chunk carries the signal.
    pub matches: fn(&str) -> bool,
    /// How long the signal stays active after a matching chunk, in milliseconds.
    pub hold_ms: f64,
}

#[derive(Debug, Clone, Copy)]
struct Slot<Name> {
    name: Name,
    spec: RawStdinSignalSpec,
    /// When the open hold window closes; `None` while closed.
    until: Option<f64>,
}

/// One hold window per declared signal.
#[derive(Debug, Clone)]
pub struct RawStdinSignals<Name> {
    slots: Vec<Slot<Name>>,
}

impl<Name: Copy + PartialEq> RawStdinSignals<Name> {
    /// Declares the signals, all closed.
    pub fn new(specs: &[(Name, RawStdinSignalSpec)]) -> Self {
        Self {
            slots: specs
                .iter()
                .map(|&(name, spec)| Slot {
                    name,
                    spec,
                    until: None,
                })
                .collect(),
        }
    }

    /// Handles one raw chunk that arrived at `now_ms`: every matching signal opens, or
    /// restarts, its hold window.
    pub fn on_raw_chunk(&mut self, raw: &str, now_ms: f64) {
        for slot in &mut self.slots {
            if (slot.spec.matches)(raw) {
                slot.until = Some(now_ms + slot.spec.hold_ms);
            }
        }
    }

    /// Whether the signal's hold window is open at `now_ms`.
    pub fn is_active(&self, name: Name, now_ms: f64) -> bool {
        self.slots
            .iter()
            .find(|slot| slot.name == name)
            .and_then(|slot| slot.until)
            .is_some_and(|until| now_ms < until)
    }

    /// Closes the signal's hold window now, so it triggers at most one action.
    pub fn consume(&mut self, name: Name) {
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.name == name) {
            slot.until = None;
        }
    }

    /// The next time an open window closes, for a caller that redraws on expiry.
    pub fn next_deadline(&self) -> Option<f64> {
        self.slots
            .iter()
            .filter_map(|slot| slot.until)
            .min_by(f64::total_cmp)
    }

    /// Closes every window, as the reference does when its component unmounts.
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.until = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RawStdinSignalSpec, RawStdinSignals, is_mouse_report_sequence};

    #[test]
    fn recognises_sgr_and_x10_mouse_reports_only() {
        assert!(is_mouse_report_sequence("\u{1b}[<0;26;24M"));
        assert!(is_mouse_report_sequence("\u{1b}[<64;3;4m"));
        assert!(is_mouse_report_sequence("\u{1b}[M !!"));
        // A fragment without ESC.
        assert!(!is_mouse_report_sequence("[<0;26;24M"));
        assert!(!is_mouse_report_sequence("\u{1b}[A"));
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Signal {
        Mouse,
        Backtab,
    }

    fn is_backtab(raw: &str) -> bool {
        raw == "\u{1b}[Z"
    }

    #[test]
    fn signals_open_on_a_matching_chunk_expire_can_be_consumed_and_are_cleaned_up() {
        let mut signals = RawStdinSignals::new(&[
            (
                Signal::Mouse,
                RawStdinSignalSpec {
                    matches: is_mouse_report_sequence,
                    hold_ms: 40.0,
                },
            ),
            (
                Signal::Backtab,
                RawStdinSignalSpec {
                    matches: is_backtab,
                    hold_ms: 40.0,
                },
            ),
        ]);
        signals.on_raw_chunk("\u{1b}[<0;1;1M", 0.0);
        assert!(signals.is_active(Signal::Mouse, 5.0));
        assert!(!signals.is_active(Signal::Backtab, 5.0));
        // The hold window expires.
        assert!(!signals.is_active(Signal::Mouse, 65.0));

        signals.on_raw_chunk("\u{1b}[Z", 65.0);
        assert!(signals.is_active(Signal::Backtab, 70.0));
        signals.consume(Signal::Backtab);
        // Consume closes the window at once.
        assert!(!signals.is_active(Signal::Backtab, 70.0));

        // A repeated sequence restarts the window rather than stacking.
        signals.on_raw_chunk("\u{1b}[<0;1;1M", 100.0);
        signals.on_raw_chunk("\u{1b}[<0;1;1M", 130.0);
        assert!(signals.is_active(Signal::Mouse, 160.0));
        assert_eq!(signals.next_deadline(), Some(170.0));

        signals.clear();
        assert!(!signals.is_active(Signal::Mouse, 160.0));
        assert_eq!(signals.next_deadline(), None);
    }
}
