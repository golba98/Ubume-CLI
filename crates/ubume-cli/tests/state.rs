//! Replays `golden/cli/state.json`: what the reference's `useState` shows to the handlers of
//! one read, what it draws afterwards, and which effects run.

use serde::Deserialize;
use ubume_cli::runtime::state::State;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Op {
    op: String,
    #[serde(default)]
    value: i64,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Seen {
    count: i64,
    record: i64,
    follower: i64,
}

#[derive(Deserialize)]
struct Step {
    keys: Vec<Vec<Op>>,
    seen: Vec<Seen>,
    rendered: Seen,
    effects: Vec<String>,
}

#[derive(Deserialize)]
struct Case {
    mounted: Vec<String>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The golden's component: three states and an effect on each.
#[derive(Default)]
struct Component {
    count: State<i64>,
    record: State<i64>,
    follower: State<i64>,
    /// The versions each effect last ran with; none before the first drawing.
    ran_with: Option<[u64; 3]>,
}

impl Component {
    fn seen(&self) -> Seen {
        Seen {
            count: *self.count.get(),
            record: *self.record.get(),
            follower: *self.follower.get(),
        }
    }

    /// Draws and runs effects until nothing changes, as the application does after a batch.
    fn settle(&mut self) -> Vec<String> {
        let mut log = Vec::new();
        loop {
            self.count.commit();
            self.record.commit();
            self.follower.commit();
            let versions = [
                self.count.version(),
                self.record.version(),
                self.follower.version(),
            ];
            if self.ran_with == Some(versions) {
                return log;
            }
            let last = self.ran_with.replace(versions);
            let due = |index: usize| last.is_none_or(|last| last[index] != versions[index]);
            if due(0) {
                log.push(format!("count {}", self.count.get()));
                self.follower.set(self.count.get() / 2);
            }
            if due(1) {
                log.push(format!("record {}", self.record.get()));
            }
            if due(2) {
                log.push(format!("follower {}", self.follower.get()));
            }
        }
    }
}

#[test]
fn state_changes_show_as_they_do_in_the_reference() {
    let golden: Golden = load_golden("cli", "state.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        let mut component = Component::default();
        let mounted = component.settle();
        report.check(
            || format!("case {number} mounted"),
            mounted,
            case.mounted.clone(),
        );
        for (index, step) in case.steps.iter().enumerate() {
            for (key, ops) in step.keys.iter().enumerate() {
                let what = || format!("case {number} step {index} key {key}");
                report.check(what, &component.seen(), &step.seen[key]);
                for op in ops {
                    let count = &mut component.count;
                    match op.op.as_str() {
                        "set" => count.set(op.value),
                        "setFromRendered" => count.set(count.get() + op.value),
                        "update" => count.update(|latest| latest + op.value),
                        "keep" => count.update(|latest| *latest),
                        "replace" => component.record.replace(op.value),
                        other => panic!("unknown operation {other}"),
                    }
                }
            }
            let effects = component.settle();
            let what = || format!("case {number} step {index}");
            report.check(what, &effects, &step.effects);
            report.check(what, &component.seen(), &step.rendered);
        }
    }
    report.finish("state");
}
