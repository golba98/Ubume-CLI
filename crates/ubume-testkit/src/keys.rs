//! Recordings of what a panel does with each key, apart from how it looks: what it asks the
//! application to do, and what is selected, typed and scrolled afterwards.
//!
//! They are snapshots, `snapshots/<folder>/<name>.jsonl`. A line with `case` opens the panel;
//! every line after it is one thing typed. A step without `state` left it as it was.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::snapshot::{Snapshots, load_records};

/// One way to open a panel, and what is then typed into it.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyCase {
    pub case: String,
    /// What the panel is opened with, and its size where that matters.
    pub props: Value,
    /// What it asks for when it opens.
    pub calls: Vec<Value>,
    pub state: Value,
    pub steps: Vec<KeyStep>,
}

/// One thing typed, and what followed.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyStep {
    /// The bytes as the terminal sends them; `None` where only time passes.
    pub keys: Option<String>,
    /// The milliseconds that pass afterwards.
    pub wait: u64,
    pub calls: Vec<Value>,
    pub state: Value,
}

/// What follows a step: the calls, and the state.
type Outcome = (Vec<Value>, Value);

impl KeyCase {
    /// This case with what follows each step now: `opened` once the panel is open, then
    /// whatever `press` says of each step.
    pub fn rerun(&self, opened: Outcome, mut press: impl FnMut(&KeyStep) -> Outcome) -> KeyCase {
        KeyCase {
            case: self.case.clone(),
            props: self.props.clone(),
            calls: opened.0,
            state: opened.1,
            steps: self
                .steps
                .iter()
                .map(|step| {
                    let (calls, state) = press(step);
                    KeyStep {
                        keys: step.keys.clone(),
                        wait: step.wait,
                        calls,
                        state,
                    }
                })
                .collect(),
        }
    }

    fn same_but_for_the_name(&self, other: &KeyCase) -> bool {
        self.props == other.props
            && self.calls == other.calls
            && self.state == other.state
            && self.steps == other.steps
    }
}

/// A line of a recording.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Open {
        case: String,
        props: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calls: Vec<Value>,
        state: Value,
    },
    Step {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keys: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        wait: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calls: Vec<Value>,
        /// Doubled, because `null` is a state too.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        state: Option<Value>,
    },
}

fn is_zero(number: &u64) -> bool {
    *number == 0
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn lines(cases: &[KeyCase]) -> Vec<Line> {
    let mut lines = Vec::new();
    for case in cases {
        lines.push(Line::Open {
            case: case.case.clone(),
            props: case.props.clone(),
            calls: case.calls.clone(),
            state: case.state.clone(),
        });
        let mut before = &case.state;
        for step in &case.steps {
            lines.push(Line::Step {
                keys: step.keys.clone(),
                wait: step.wait,
                calls: step.calls.clone(),
                state: (step.state != *before).then(|| step.state.clone()),
            });
            before = &step.state;
        }
    }
    lines
}

fn cases(lines: Vec<Line>) -> Vec<KeyCase> {
    let mut cases: Vec<KeyCase> = Vec::new();
    for line in lines {
        match line {
            Line::Open {
                case,
                props,
                calls,
                state,
            } => cases.push(KeyCase {
                case,
                props,
                calls,
                state,
                steps: Vec::new(),
            }),
            Line::Step {
                keys,
                wait,
                calls,
                state,
            } => {
                let case = cases.last_mut().expect("a case before the first step");
                let before = case.steps.last().map_or(&case.state, |step| &step.state);
                let state = state.unwrap_or_else(|| before.clone());
                case.steps.push(KeyStep {
                    keys,
                    wait,
                    calls,
                    state,
                });
            }
        }
    }
    cases
}

impl Snapshots {
    /// Compares `cases` with the recording `<name>.jsonl`. Of cases that differ only in their
    /// name, such as the same keys in another theme, the first is kept.
    #[track_caller]
    pub fn keys(&mut self, name: &str, cases: &[KeyCase]) {
        let mut distinct: Vec<KeyCase> = Vec::new();
        for case in cases {
            if !distinct.iter().any(|kept| kept.same_but_for_the_name(case)) {
                distinct.push(case.clone());
            }
        }
        self.records(name, &lines(&distinct));
    }
}

/// Types the recording `snapshots/<folder>/<name>.jsonl` again and compares what follows. `run`
/// opens a panel with the case's props and gives back [`KeyCase::rerun`].
#[track_caller]
pub fn rerun_keys(folder: &str, name: &str, run: impl Fn(&KeyCase) -> KeyCase) {
    let recorded = cases(load_records(folder, name));
    assert!(!recorded.is_empty(), "{folder}/{name} has no cases");
    let now: Vec<KeyCase> = recorded.iter().map(run).collect();
    let mut snapshots = Snapshots::new(folder);
    snapshots.keys(name, &now);
    snapshots.finish();
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn case(name: &str) -> KeyCase {
        let step = |keys: Option<&str>, wait, calls: &[&str], state| KeyStep {
            keys: keys.map(str::to_string),
            wait,
            calls: calls.iter().map(|call| json!(call)).collect(),
            state,
        };
        KeyCase {
            case: name.into(),
            props: json!({ "rows": 3 }),
            calls: Vec::new(),
            state: json!({ "at": 0 }),
            steps: vec![
                step(Some("\u{1b}[B"), 0, &[], json!({ "at": 1 })),
                step(None, 25, &[], json!({ "at": 1 })),
                step(Some("\r"), 0, &["choose"], Value::Null),
                step(Some("x"), 0, &[], Value::Null),
            ],
        }
    }

    #[test]
    fn a_recording_is_short_and_read_back_whole() {
        let written: Vec<String> = lines(&[case("a"), case("b")])
            .iter()
            .map(|line| serde_json::to_string(line).unwrap())
            .collect();
        assert_eq!(
            written[..5],
            [
                r#"{"case":"a","props":{"rows":3},"state":{"at":0}}"#,
                r#"{"keys":"\u001b[B","state":{"at":1}}"#,
                r#"{"wait":25}"#,
                r#"{"keys":"\r","calls":["choose"],"state":null}"#,
                r#"{"keys":"x"}"#,
            ]
        );
        let read = written
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(cases(read), [case("a"), case("b")]);
    }

    #[test]
    fn running_a_case_again_keeps_what_is_typed() {
        let mut typed = Vec::new();
        let again = case("a").rerun((vec![json!("open")], json!(1)), |step| {
            typed.push(step.keys.clone());
            (Vec::new(), json!(2))
        });
        assert_eq!(typed.len(), 4);
        assert_eq!(again.calls, [json!("open")]);
        assert!(again.steps.iter().all(|step| step.state == json!(2)));
        assert_eq!(again.steps[1].wait, 25);
    }
}
