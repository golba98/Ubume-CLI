//! Replays the workbench goldens dumped by `parity/ui/panels_sessions_workbench_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key
//! (including what the store and the rewind were asked); plus the cases of the colocated
//! reference test (`WorkbenchPanel.test.tsx`).

mod panel_support;
mod panels_sessions_support;

use std::collections::HashMap;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use panels_sessions_support::{PanelLayoutJson, panel_layout, zone};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::session::types::TimelineEvent;
use ubume_core::session::workbench::QueuedPrompt;
use ubume_core::workspace::checkpoints::{FileBoundary, FileCheckpoint, RestoreOperation};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::workbench_panel::{
    ChangedFiles, WorkbenchAction, WorkbenchProps, WorkbenchState, WorkbenchView, view,
};

#[derive(Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct Behavior {
    preview_error: Option<String>,
    patch_error: Option<String>,
    rewind_error: Option<String>,
    operations: Option<Vec<RestoreOperation>>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    view: String,
    events: Option<String>,
    queue: Option<usize>,
    paused: Option<bool>,
    checkpoints: Option<usize>,
    restored: Option<bool>,
    store: Option<bool>,
    behavior: Option<Behavior>,
}

#[derive(Deserialize)]
struct Step {
    write: Option<String>,
    wait: f64,
    frame: String,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: Option<PanelLayoutJson>,
    offset: i32,
    props: PropsJson,
    initial: Recorded,
    frames: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    events: HashMap<String, Vec<TimelineEvent>>,
    queue: Vec<QueuedPrompt>,
    checkpoints: Vec<FileCheckpoint>,
    restored: FileBoundary,
    patches: HashMap<String, String>,
    operations: Vec<RestoreOperation>,
    cases: Vec<Case>,
}

/// The fake store the parity script uses: files differ when their records do.
struct FakeStore;

impl ChangedFiles for FakeStore {
    fn changed(&self, before: &FileBoundary, after: &FileBoundary) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for key in before.files.keys().chain(after.files.keys()) {
            if !keys.contains(key) && before.files.get(key) != after.files.get(key) {
                keys.push(key.clone());
            }
        }
        keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        keys
    }
}

/// The panel with the props it was last drawn with, and the requests not yet answered.
#[derive(Clone)]
struct Panel {
    state: WorkbenchState,
    view: WorkbenchView,
    events: Vec<TimelineEvent>,
    queue: Vec<QueuedPrompt>,
    paused: bool,
    checkpoints: Vec<FileCheckpoint>,
    restored: Option<FileBoundary>,
    store: bool,
    behavior: Behavior,
    offset: i32,
    layout: Option<PanelLayout>,
    outbox: Vec<WorkbenchAction>,
}

fn view_of(id: &str) -> WorkbenchView {
    match id {
        "queue" => WorkbenchView::Queue,
        "transcript" => WorkbenchView::Transcript,
        "diff" => WorkbenchView::Diff,
        _ => WorkbenchView::Rewind,
    }
}

impl Panel {
    fn props(&self, focused: bool) -> WorkbenchProps<'_> {
        WorkbenchProps {
            view: self.view,
            events: &self.events,
            queue: &self.queue,
            paused: self.paused,
            checkpoints: &self.checkpoints,
            restored_file_boundary: self.restored.as_ref(),
            store: if self.store { Some(&FakeStore) } else { None },
            zone: zone(self.offset),
            focused,
        }
    }

    fn settle(&mut self) {
        let mut state = self.state.clone();
        let _ = state.settle(&self.props(true), self.layout.as_ref());
        self.state = state;
    }

    /// Answers every request the way the script's fake store and rewind do, as the
    /// reference's promises settle before the next frame.
    fn answer(
        &mut self,
        patches: &HashMap<String, String>,
        operations: &[RestoreOperation],
    ) -> Vec<Value> {
        let mut calls = Vec::new();
        loop {
            let requests = std::mem::take(&mut self.outbox);
            if requests.is_empty() {
                break;
            }
            for request in requests {
                match request {
                    WorkbenchAction::Preview { token, .. } => {
                        let result = match &self.behavior.preview_error {
                            Some(message) => Err(message.clone()),
                            None => Ok(self
                                .behavior
                                .operations
                                .clone()
                                .unwrap_or_else(|| operations.to_vec())),
                        };
                        self.state.previewed(token, result);
                    }
                    WorkbenchAction::Patch { token, path, .. } => {
                        let result = match &self.behavior.patch_error {
                            Some(message) => Err(message.clone()),
                            None => Ok(patches
                                .get(&path)
                                .cloned()
                                .unwrap_or_else(|| format!("no patch for {path}"))),
                        };
                        self.state.patched(token, result);
                    }
                    WorkbenchAction::Rewind { token, .. } => {
                        let result = match &self.behavior.rewind_error {
                            Some(message) => Err(message.clone()),
                            None => Ok(()),
                        };
                        let actions = self.state.rewound(token, result);
                        calls.extend(self::calls(actions));
                    }
                    _ => {}
                }
            }
            self.settle();
        }
        calls
    }

    fn draw(&self, focused: bool, theme_name: &str) -> ubume_layout::Element {
        view(
            &self.props(focused),
            &self.state,
            theme(theme_name),
            self.layout.as_ref(),
        )
    }
}

fn calls(actions: Vec<WorkbenchAction>) -> Vec<Value> {
    actions
        .into_iter()
        .map(|action| match action {
            WorkbenchAction::Queue { action, id } => {
                json!(format!(
                    "queue:{}:{}",
                    action.id(),
                    id.as_deref().unwrap_or("-")
                ))
            }
            WorkbenchAction::Close => json!("close"),
            WorkbenchAction::Preview { checkpoints, .. } => json!(format!(
                "preview:{}",
                checkpoints
                    .iter()
                    .map(|checkpoint| checkpoint.id.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            )),
            WorkbenchAction::Patch { path, .. } => json!(format!("patch:{path}")),
            WorkbenchAction::Rewind {
                checkpoint,
                mode,
                operations,
                ..
            } => json!(format!(
                "rewind:{}:{}:{}",
                checkpoint.id,
                mode.id(),
                operations.len()
            )),
        })
        .collect()
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        let layout = rendered.layout;
        let actions = self
            .state
            .input(&rendered.state, input, key, &props, layout.as_ref());
        for action in &actions {
            if matches!(
                action,
                WorkbenchAction::Preview { .. }
                    | WorkbenchAction::Patch { .. }
                    | WorkbenchAction::Rewind { .. }
            ) {
                self.outbox.push(action.clone());
            }
        }
        calls(actions)
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.settle();
        Vec::new()
    }
}

fn replay(file: &str, name: &str) {
    let golden: Golden = load_golden("ui", file);
    let mut report = Report::default();
    for case in &golden.cases {
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let props = &case.props;
        let mut panel = Panel {
            state: WorkbenchState::new(),
            view: view_of(&props.view),
            events: golden.events[props.events.as_deref().unwrap_or("none")].clone(),
            queue: golden.queue[..props.queue.unwrap_or(0)].to_vec(),
            paused: props.paused.unwrap_or(false),
            checkpoints: golden.checkpoints[..props.checkpoints.unwrap_or(0)].to_vec(),
            restored: props
                .restored
                .unwrap_or(false)
                .then(|| golden.restored.clone()),
            store: props.store.unwrap_or(false),
            behavior: props.behavior.clone().unwrap_or_default(),
            offset: case.offset,
            layout: case.panel_layout.as_ref().map(panel_layout),
            outbox: Vec::new(),
        };
        panel.settle();
        let mut ink = InkInput::new();
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused, &case.theme),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let mut got = ink.step(&mut panel, step.write.as_deref(), step.wait);
            got.extend(panel.answer(&golden.patches, &golden.operations));
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                got,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &panel.draw(ink.focused, &case.theme),
                case.columns,
                &step.frame,
            );
        }
    }
    report.finish(name);
}

#[test]
fn workbench_states_match_the_reference_a() {
    replay(
        "panels_sessions_workbench_panel_frames_a.json",
        "panels_sessions_workbench_panel_frames_a",
    );
}

#[test]
fn workbench_states_match_the_reference_b() {
    replay(
        "panels_sessions_workbench_panel_frames_b.json",
        "panels_sessions_workbench_panel_frames_b",
    );
}

#[test]
fn workbench_key_sequences_match_the_reference_a() {
    replay(
        "panels_sessions_workbench_panel_keys_a.json",
        "panels_sessions_workbench_panel_keys_a",
    );
}

#[test]
fn workbench_key_sequences_match_the_reference_b() {
    replay(
        "panels_sessions_workbench_panel_keys_b.json",
        "panels_sessions_workbench_panel_keys_b",
    );
}

// The cases of the colocated reference test (`WorkbenchPanel.test.tsx`).

/// A workbench driven one key at a time, drawing after every key.
struct Bench {
    panel: Panel,
    log: Vec<String>,
}

impl Bench {
    fn new(view: WorkbenchView) -> Bench {
        let mut panel = Panel {
            state: WorkbenchState::new(),
            view,
            events: Vec::new(),
            queue: Vec::new(),
            paused: false,
            checkpoints: Vec::new(),
            restored: None,
            store: false,
            behavior: Behavior::default(),
            offset: 0,
            layout: Some(PanelLayout {
                mode: ubume_ui::layout::LayoutMode::Expanded,
                available_rows: 30,
                available_cols: 100,
            }),
            outbox: Vec::new(),
        };
        panel.settle();
        Bench {
            panel,
            log: Vec::new(),
        }
    }

    fn key(&mut self, chunk: &str) {
        let parsed = panel_support_parse(chunk);
        let rendered = self.panel.clone();
        let mut calls = Panel::key(
            &mut self.panel,
            &rendered,
            &parsed.0,
            &parsed.1,
            true,
            &mut true,
            0.0,
        );
        self.panel.settle();
        calls.extend(self.panel.answer(&HashMap::new(), &[]));
        self.log.extend(
            calls
                .iter()
                .map(|call| call.as_str().unwrap_or("").to_string()),
        );
    }

    fn frame(&self) -> String {
        let ansi = ubume_layout::render_to_string(&self.panel.draw(false, "purple"), 100);
        let rows = ansi.split('\n').count() as u16;
        ubume_testkit::Grid::from_ansi(&ansi, 100, rows)
            .text()
            .join("\n")
    }
}

fn panel_support_parse(chunk: &str) -> (String, Key) {
    let parsed = ubume_term::input::parse_input(chunk);
    (parsed.input, parsed.key)
}

fn checkpoint(id: &str, prompt: &str) -> FileCheckpoint {
    serde_json::from_value(json!({
        "id": id, "turnId": 1, "messageCount": 0, "prompt": prompt,
        "before": { "files": {}, "complete": true, "skipped": [] }
    }))
    .expect("a checkpoint")
}

fn queued(id: &str) -> QueuedPrompt {
    serde_json::from_value(json!({
        "id": id, "display": id, "submitted": id, "images": [], "createdAt": 1
    }))
    .expect("a queued prompt")
}

#[test]
fn transcript_search_stays_filtered_after_acceptance_and_expands_the_matched_output() {
    let mut bench = Bench::new(WorkbenchView::Transcript);
    bench.panel.events = serde_json::from_value(json!([
        { "id": 1, "type": "system", "createdAt": 1, "title": "needle", "content": "detail retained" },
        { "id": 2, "type": "system", "createdAt": 2, "title": "unrelated", "content": "other output" }
    ]))
    .expect("events");
    bench.panel.settle();
    bench.key("/");
    bench.key("needle");
    bench.key("\r");
    assert!(bench.frame().contains("needle"));
    assert!(!bench.frame().contains("unrelated"));
    bench.key("\r");
    assert!(bench.frame().contains("detail retained"));
}

#[test]
fn rewind_previews_the_selected_mode_and_only_applies_after_a_second_enter() {
    let mut bench = Bench::new(WorkbenchView::Rewind);
    bench.panel.checkpoints = vec![checkpoint("1", "original instruction")];
    bench.panel.settle();
    bench.key("c");
    assert!(bench.log.is_empty());
    assert!(bench.frame().contains("Press Enter to apply"));
    bench.key("\r");
    assert_eq!(bench.log, vec!["rewind:1:conversation:0", "close"]);
}

#[test]
fn queue_navigation_targets_the_selected_instruction_for_edit_reorder_and_delete() {
    let mut bench = Bench::new(WorkbenchView::Queue);
    bench.panel.queue = vec![queued("first"), queued("second")];
    bench.panel.settle();
    for chunk in ["\u{1b}[B", "e", "[", "d"] {
        bench.key(chunk);
    }
    assert_eq!(
        bench.log,
        vec![
            "queue:edit:second",
            "queue:up:second",
            "queue:remove:second"
        ]
    );
}

#[test]
fn ctrl_c_cannot_select_conversation_rewind_or_a_plain_letter_panel_action() {
    let mut bench = Bench::new(WorkbenchView::Rewind);
    bench.panel.checkpoints = vec![checkpoint("1", "instruction")];
    bench.panel.settle();
    bench.key("\u{3}");
    assert!(!bench.frame().contains("Press Enter to apply"));
    assert!(bench.log.is_empty());
}

#[test]
fn file_rewind_without_a_store_reports_it_is_unavailable() {
    let mut bench = Bench::new(WorkbenchView::Rewind);
    bench.panel.checkpoints = vec![checkpoint("1", "instruction")];
    bench.panel.settle();
    bench.key("f");
    assert!(
        bench
            .frame()
            .contains("File recovery is unavailable for this conversation.")
    );
    assert!(!bench.panel.state.working());
}

#[test]
fn answers_for_unknown_tokens_are_dropped() {
    let mut state = WorkbenchState::new();
    state.previewed(99, Ok(Vec::new()));
    state.patched(99, Ok("x".into()));
    assert!(!state.working());
}
