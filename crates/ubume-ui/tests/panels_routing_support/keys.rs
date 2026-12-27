//! Records what a routing panel does with each key, and types such a recording again.

use serde_json::Value;
use ubume_testkit::{KeyCase, KeyStep, Snapshots};

use crate::panel_support::{Driven, InkInput};

/// One step of a case being recorded.
pub fn step(write: Option<&str>, wait: f64, calls: Vec<Value>, state: Value) -> KeyStep {
    KeyStep {
        keys: write.map(str::to_string),
        wait: wait as u64,
        calls,
        state,
    }
}

/// Compares `cases` with `snapshots/<folder>/keys.jsonl`.
#[track_caller]
pub fn record(folder: &str, cases: &[KeyCase]) {
    let mut snapshots = Snapshots::new(folder);
    snapshots.keys("keys", cases);
    snapshots.finish();
}

/// Types the steps of `case` into `panel`, opened from the case's props. `change` is told the
/// number of each step before it is typed, for props that change under an open panel.
pub fn rerun<D: Driven>(
    case: &KeyCase,
    mut panel: D,
    state: impl Fn(&D) -> Value,
    mut change: impl FnMut(&mut D, &InkInput, usize),
) -> KeyCase {
    let mut ink = InkInput::new();
    let mut number = 0;
    let opened = (Vec::new(), state(&panel));
    case.rerun(opened, |step| {
        change(&mut panel, &ink, number);
        number += 1;
        let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
        (calls, state(&panel))
    })
}
