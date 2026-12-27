//! Replays the workbench goldens dumped by `parity/ui/panels_sessions_workbench_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key
//! (including what the store and the rewind were asked); plus the cases of the colocated
//! reference test (`WorkbenchPanel.test.tsx`).
//!
//! Every replayed case is also recorded without its frames, in `snapshots/ui/workbench_panel/`:
//! what each key asks for, and the selection, scrolling, search, turn and open views that
//! follow. The recording is then typed again from what it holds alone, with the session of
//! `panels_sessions_support/workbench_panel.json`.

mod panel_support;
mod panels_sessions_support;

use std::collections::HashMap;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use panels_sessions_support::{PanelLayoutJson, panel_layout, zone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ubume_core::session::types::TimelineEvent;
use ubume_core::session::workbench::QueuedPrompt;
use ubume_core::workspace::checkpoints::{FileBoundary, FileCheckpoint, RestoreOperation};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::workbench_panel::{
    ChangedFiles, WorkbenchAction, WorkbenchProps, WorkbenchState, WorkbenchView, view,
};

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct Behavior {
    preview_error: Option<String>,
    patch_error: Option<String>,
    rewind_error: Option<String>,
    operations: Option<Vec<RestoreOperation>>,
}

#[derive(Serialize, Deserialize, Clone)]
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

/// The lists a case's props point into.
#[derive(Deserialize)]
struct Session {
    events: HashMap<String, Vec<TimelineEvent>>,
    queue: Vec<QueuedPrompt>,
    checkpoints: Vec<FileCheckpoint>,
    restored: FileBoundary,
    patches: HashMap<String, String>,
    operations: Vec<RestoreOperation>,
}

#[derive(Deserialize)]
struct Golden {
    #[serde(flatten)]
    session: Session,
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

/// What a recording opens the panel with.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Opening {
    #[serde(flatten)]
    props: PropsJson,
    layout: Option<PanelLayoutJson>,
    zone: i32,
}

impl Panel {
    fn open(opening: &Opening, session: &Session) -> Panel {
        let props = &opening.props;
        let mut panel = Panel {
            state: WorkbenchState::new(),
            view: view_of(&props.view),
            events: session.events[props.events.as_deref().unwrap_or("none")].clone(),
            queue: session.queue[..props.queue.unwrap_or(0)].to_vec(),
            paused: props.paused.unwrap_or(false),
            checkpoints: session.checkpoints[..props.checkpoints.unwrap_or(0)].to_vec(),
            restored: props
                .restored
                .unwrap_or(false)
                .then(|| session.restored.clone()),
            store: props.store.unwrap_or(false),
            behavior: props.behavior.clone().unwrap_or_default(),
            offset: opening.zone,
            layout: opening.layout.as_ref().map(panel_layout),
            outbox: Vec::new(),
        };
        panel.settle();
        panel
    }

    /// One thing typed, then the answers to what the panel asked for.
    fn step(
        &mut self,
        ink: &mut InkInput,
        session: &Session,
        write: Option<&str>,
        wait: f64,
    ) -> Vec<Value> {
        let mut calls = ink.step(self, write, wait);
        calls.extend(self.answer(&session.patches, &session.operations));
        calls
    }
}

/// Everything a person could see change.
fn state(panel: &Panel) -> Value {
    let workbench = &panel.state;
    let (selected, first, listed) = workbench.shown(&panel.props(true), panel.layout.as_ref());
    let preview = workbench.preview().map(|(mode, checkpoint, operations)| {
        json!({ "mode": mode.id(), "checkpoint": checkpoint, "operations": operations })
    });
    json!({
        "index": workbench.index(),
        "selected": selected,
        "first": first,
        "listed": listed,
        "turn": workbench.turn(),
        "query": workbench.query(),
        "searching": workbench.searching(),
        "expanded": workbench.expanded(),
        "patch": workbench.patch().and_then(|patch| patch.lines().next()),
        "preview": preview,
        "notice": workbench.notice(),
        "working": workbench.working(),
    })
}

fn rerun(case: &KeyCase) -> KeyCase {
    let opening: Opening = serde_json::from_value(case.props.clone()).expect("props");
    let session: Session =
        serde_json::from_str(include_str!("panels_sessions_support/workbench_panel.json"))
            .expect("fixtures");
    let mut panel = Panel::open(&opening, &session);
    let mut ink = InkInput::new();
    case.rerun((Vec::new(), state(&panel)), |step| {
        let wait = step.wait as f64;
        let calls = panel.step(&mut ink, &session, step.keys.as_deref(), wait);
        (calls, state(&panel))
    })
}

fn replay(file: &str, name: &str, part: &str) {
    let golden: Golden = load_golden("ui", file);
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let opening = Opening {
            props: case.props.clone(),
            layout: case.panel_layout.clone(),
            zone: case.offset,
        };
        let mut panel = Panel::open(&opening, &golden.session);
        let mut ink = InkInput::new();
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused, &case.theme),
            case.columns,
            &case.initial.frame,
        );
        let mut keys = KeyCase {
            case: what(""),
            props: serde_json::to_value(&opening).expect("props"),
            calls: case.initial.calls.clone(),
            state: state(&panel),
            steps: Vec::new(),
        };
        for (index, step) in case.frames.iter().enumerate() {
            let write = step.write.as_deref();
            let got = panel.step(&mut ink, &golden.session, write, step.wait);
            keys.steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: got.clone(),
                state: state(&panel),
            });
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
        recorded.push(keys);
    }
    report.finish(name);
    let folder = format!("ui/workbench_panel/{part}");
    let mut snapshots = Snapshots::new(&folder);
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    rerun_keys(&folder, "keys", rerun);
}

#[test]
fn workbench_states_match_the_reference_a() {
    replay(
        "panels_sessions_workbench_panel_frames_a.json",
        "panels_sessions_workbench_panel_frames_a",
        "frames_a",
    );
}

#[test]
fn workbench_states_match_the_reference_b() {
    replay(
        "panels_sessions_workbench_panel_frames_b.json",
        "panels_sessions_workbench_panel_frames_b",
        "frames_b",
    );
}

#[test]
fn workbench_key_sequences_match_the_reference_a() {
    replay(
        "panels_sessions_workbench_panel_keys_a.json",
        "panels_sessions_workbench_panel_keys_a",
        "keys_a",
    );
}

#[test]
fn workbench_key_sequences_match_the_reference_b() {
    replay(
        "panels_sessions_workbench_panel_keys_b.json",
        "panels_sessions_workbench_panel_keys_b",
        "keys_b",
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
