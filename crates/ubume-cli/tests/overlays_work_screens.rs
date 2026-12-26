//! Replays `golden/cli/overlays_work_screens.json`: the screens of the work overlays (the
//! workbench, the tool approval, the import confirmation, the usage and the update prompt) as
//! the reference's `App` draws them after the same keys, against the screens this application
//! draws, cell by cell with colors, at three sizes. The scenarios are in the golden: what
//! files exist, what answers prompts, and what is typed.

mod app_overlays;
mod app_support;
mod gaps_run;
mod overlays_work;

use std::collections::BTreeMap;
use std::sync::Arc;

use overlays_work::providers::provider;
use overlays_work::{Action, pace, press_text, run_plan, see, until, work_host};
use serde::Deserialize;
use ubume_core::providers::types::BackendProvider;
use ubume_core::session::app_session::SessionAction;
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer, load_golden};

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
    results: Vec<Outcome>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    provider: String,
    route: String,
    files: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    #[serde(rename = "fakeNpm")]
    fake_npm: Option<String>,
    #[serde(rename = "distTags")]
    dist_tags: Option<String>,
    steps: Vec<Op>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Op {
    Type { text: String },
    Key { key: String },
    Chars { text: String },
    Release,
    Wait { ms: u64 },
    Snap,
}

#[derive(Deserialize)]
struct Outcome {
    scenario: String,
    columns: u16,
    rows: u16,
    frames: Vec<Frame>,
}

#[derive(Deserialize)]
struct Frame {
    name: String,
    ansi: String,
}

const SETTINGS: &str = r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}},"updateCheck":{"enabled":false}}"##;

fn bytes_of(key: &str) -> &'static str {
    match key {
        "enter" => "\r",
        "esc" => "\x1b",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "tab" => "\t",
        "pgup" => "\x1b[5~",
        "pgdn" => "\x1b[6~",
        "home" => "\x1b[H",
        "end" => "\x1b[F",
        "delete" => "\x1b[3~",
        "space" => " ",
        other => panic!("unknown key {other}"),
    }
}

/// What the picture `frame` of an update shows once the installer has got as far as it does
/// there.
fn installer_text(scenario: &str, frame: &str) -> Option<&'static str> {
    if !scenario.starts_with("update-") {
        return None;
    }
    match frame {
        "installing" | "installing again" => Some("added 1 package in 2s"),
        "installed" => Some("installed successfully"),
        "failed" => Some("Update failed."),
        "denied" => Some("npm could not write"),
        _ => None,
    }
}

/// What the pause number `pause` of an approval scenario is for: the scripted provider asks its
/// next question, or it has all its answers and reports them.
fn approval_reached(provider: &str, pause: usize) -> Vec<Action> {
    let asks = match provider {
        "approving" => 1,
        "approving-twice" => 2,
        _ => return Vec::new(),
    };
    if pause > asks {
        return until("the provider reported its answers", |app| {
            !gaps_run::replies(app).is_empty()
        });
    }
    let id = format!("req-{pause}");
    until("the provider asks its question", move |app| {
        let request = app.state.tool_approval.get().as_ref();
        request.is_some_and(|request| request.request_id.as_ref() == Some(&id))
    })
}

/// The steps of a scenario as actions of the plan, with the reference's own pauses: it sleeps
/// in real time, so the providers' threads and the loop's timers have as long as there.
///
/// What the installer does is waited for besides: it is a real process, which takes longer than
/// the pause when the machine is busy. So is a provider's question: a key pressed before it is
/// there would answer nothing.
fn actions(scenario: &Scenario, gate: &str, frames: &[Frame]) -> Vec<Action> {
    let mut plan = vec![pace(700)];
    let mut frames = frames.iter();
    let mut pauses = 0;
    for step in &scenario.steps {
        match step {
            Op::Type { text } => {
                let text = text.clone();
                plan.push(Action::Do(Box::new(move |app, _| {
                    app.dispatch(SessionAction::SetInput {
                        value: text,
                        cursor: None,
                    });
                })));
                plan.push(pace(250));
                plan.push(Action::Do(Box::new(|app, cx| press_text(app, cx, "\r"))));
                plan.push(pace(400));
            }
            Op::Key { key } => {
                let bytes = bytes_of(key);
                plan.push(Action::Do(Box::new(move |app, cx| {
                    press_text(app, cx, bytes);
                })));
                plan.push(pace(300));
            }
            Op::Chars { text } => {
                let text = text.clone();
                plan.push(Action::Do(Box::new(move |app, cx| {
                    press_text(app, cx, &text);
                })));
                plan.push(pace(300));
            }
            Op::Release => {
                let gate = gate.to_string();
                plan.push(Action::Do(Box::new(move |_, _| {
                    std::fs::write(&gate, "").expect("the gate");
                })));
                plan.push(pace(100));
            }
            Op::Wait { ms } => {
                plan.push(pace(*ms));
                pauses += 1;
                plan.extend(approval_reached(&scenario.provider, pauses));
            }
            Op::Snap => {
                plan.push(pace(300));
                let frame = frames.next().map_or("", |frame| frame.name.as_str());
                if let Some(text) = installer_text(&scenario.name, frame) {
                    plan.extend(see(text));
                }
                plan.push(Action::Snap);
            }
        }
    }
    plan
}

fn run_one(scenario: &Scenario, outcome: &Outcome) {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let gate = format!("{root}/gate");
    let server = scenario
        .dist_tags
        .clone()
        .map(|body| LoopbackServer::start(move |_| LoopbackResponse::text(200, &body)));
    let tags = server
        .as_ref()
        .map(|server| format!("{}/dist-tags", server.url()));
    let mut extra = vec![("UBUME_FAKE_GATE", gate.as_str())];
    if let Some(tags) = &tags {
        extra.push(("UBUME_UPDATE_DIST_TAGS_URL", tags.as_str()));
    }
    for (name, value) in &scenario.env {
        extra.push((name.as_str(), value.as_str()));
    }
    let host = work_host(&sandbox, &extra);
    app_support::write(&format!("{}/.ubume-settings.json", host.home), SETTINGS);
    for (path, text) in &scenario.files {
        app_support::write(&format!("{root}/{path}"), text);
    }
    overlays_work::route(&host, &scenario.route);
    if let Some(script) = &scenario.fake_npm {
        overlays_work::write_script(&format!("{root}/bin/npm"), script);
    }
    let scripted = provider(&scenario.provider, gate.clone().into());
    let provider: Option<Arc<dyn BackendProvider>> = scripted.map(|scripted| scripted as _);
    let wanted = outcome.frames.len();
    let (_, pictures) = run_plan(&host, outcome.columns, outcome.rows, provider, |_| {
        actions(scenario, &gate, &outcome.frames)
    });
    assert_eq!(pictures.len(), wanted, "{}", scenario.name);
    let mut written = String::new();
    let mut previous = String::new();
    for (frame, delta) in outcome.frames.iter().zip(&pictures) {
        // The reference's screen is everything it wrote; ours is the same, picture by picture.
        written.push_str(&frame.ansi);
        previous.push_str(delta);
        let want = app_overlays::reference_screen(&app_overlays::Frame {
            name: frame.name.clone(),
            columns: outcome.columns,
            rows: outcome.rows,
            ansi: written.clone(),
        });
        let got = ubume_testkit::Grid::from_ansi(&previous, outcome.columns, outcome.rows);
        got.assert_looks_like(
            &want,
            &format!(
                "{}: {} at {}x{}",
                scenario.name, frame.name, outcome.columns, outcome.rows
            ),
        );
    }
}

fn replay(only: &[&str]) {
    let golden: Golden = load_golden("cli", "overlays_work_screens.json");
    let mut compared = 0;
    for outcome in &golden.results {
        if !only.is_empty() && !only.contains(&outcome.scenario.as_str()) {
            continue;
        }
        let scenario = golden
            .scenarios
            .iter()
            .find(|scenario| scenario.name == outcome.scenario)
            .expect("the scenario of a result");
        run_one(scenario, outcome);
        compared += outcome.frames.len();
    }
    assert!(compared > 0);
}

#[test]
fn the_empty_workbench_looks_like_the_references() {
    replay(&["queue-empty"]);
}

#[test]
fn the_workbench_after_a_run_looks_like_the_references() {
    replay(&["after-a-run"]);
}

#[test]
fn a_queue_behind_a_run_looks_like_the_references() {
    replay(&["queue-filled"]);
}

#[test]
fn the_usage_panel_looks_like_the_references() {
    replay(&["usage", "usage-claude"]);
}

#[test]
fn the_import_confirmation_looks_like_the_references() {
    replay(&["import-one-file", "import-two-files"]);
}

#[test]
fn the_update_prompt_looks_like_the_references() {
    replay(&[
        "update-question",
        "update-installs",
        "update-fails",
        "update-permission-denied",
        "update-installing",
    ]);
}

#[test]
fn the_tool_approval_looks_like_the_references() {
    replay(&[
        "approval-allow",
        "approval-choices",
        "approval-deny-by-escape",
        "approval-twice",
    ]);
}
