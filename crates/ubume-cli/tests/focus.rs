//! Replays `golden/cli/focus.json`: the reference's Ink deciding which component has the
//! keyboard, step by step.

use serde::Deserialize;
use ubume_cli::runtime::focus::{FocusManager, Mounted};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Item {
    key: String,
    id: String,
    auto_focus: bool,
    is_active: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: String,
    #[serde(default)]
    items: Vec<Item>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    id: String,
    active_id: Option<String>,
    focused: Vec<String>,
}

#[derive(Deserialize)]
struct Case {
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn focus_moves_as_it_does_in_the_reference() {
    let golden: Golden = load_golden("cli", "focus.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        let mut focus = FocusManager::new();
        let mut mounted: Vec<Mounted> = Vec::new();
        let mut trail = Vec::new();
        for step in &case.steps {
            match step.op.as_str() {
                "set" => {
                    mounted = step
                        .items
                        .iter()
                        .map(|item| Mounted {
                            key: item.key.clone(),
                            id: item.id.clone(),
                            auto_focus: item.auto_focus,
                            is_active: item.is_active,
                        })
                        .collect();
                    focus.sync(&mounted);
                    trail.push(format!(
                        "set {:?}",
                        mounted
                            .iter()
                            .map(|item| format!(
                                "{}={}{}{}",
                                item.key,
                                item.id,
                                if item.auto_focus { "+auto" } else { "" },
                                if item.is_active { "" } else { "-inactive" }
                            ))
                            .collect::<Vec<_>>()
                    ));
                }
                "key" => {
                    focus.on_input(&step.text);
                    trail.push(format!("key {:?}", step.text));
                }
                "focus" => {
                    focus.focus(&step.id);
                    trail.push(format!("focus {}", step.id));
                }
                "next" => {
                    focus.focus_next();
                    trail.push("next".to_string());
                }
                "previous" => {
                    focus.focus_previous();
                    trail.push("previous".to_string());
                }
                "enable" => {
                    focus.enable();
                    trail.push("enable".to_string());
                }
                "disable" => {
                    focus.disable();
                    trail.push("disable".to_string());
                }
                other => panic!("unknown step {other}"),
            }
            let focused: Vec<String> = mounted
                .iter()
                .filter(|item| focus.is_focused(&item.id))
                .map(|item| item.key.clone())
                .collect();
            let what = || format!("case {number}: {}", trail.join(" | "));
            report.check(
                what,
                focus.active_id().map(str::to_string),
                step.active_id.clone(),
            );
            report.check(
                || format!("focused components, case {number}: {}", trail.join(" | ")),
                focused,
                step.focused.clone(),
            );
        }
    }
    report.finish("focus");
}
