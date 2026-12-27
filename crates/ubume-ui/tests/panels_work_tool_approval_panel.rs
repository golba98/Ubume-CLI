//! Replays the tool approval prompt goldens dumped by
//! `parity/ui/panels_work_tool_approval_panel.ts`: every frame the reference's Ink drew, cell
//! for cell, and the selections after every key.
//!
//! What the keys do is also recorded apart from the look, in `snapshots/ui/tool_approval_panel`:
//! which request is shown, its choices, the highlighted one, the details scroll, whether it
//! is answered, and which answer every selection gives.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ubume_core::providers::tool_approval::{tool_approval_actions, tool_approval_request_id};
use ubume_core::providers::types::{ToolApprovalDecision, ToolApprovalRequest};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::layout::ActivePanelLayout;
use ubume_ui::panels::tool_approval_panel::{
    ToolApprovalPanelAction, ToolApprovalPanelLayout, ToolApprovalPanelProps,
    ToolApprovalPanelState, tool_approval_geometry, view,
};

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct ActiveJson {
    width: usize,
    height: usize,
    available_rows: usize,
    available_cols: usize,
}

impl ActiveJson {
    fn layout(self) -> ActivePanelLayout {
        ActivePanelLayout {
            width: self.width,
            height: self.height,
            available_rows: self.available_rows,
            available_cols: self.available_cols,
        }
    }
}

/// A request and the room it is shown in.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shown {
    request: ToolApprovalRequest,
    rows: usize,
    columns: usize,
    active_panel_layout: Option<ActiveJson>,
}

#[derive(Deserialize)]
struct Step {
    rerender: Option<Shown>,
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
    active_panel_layout: Option<ActiveJson>,
    request: ToolApprovalRequest,
    initial: Recorded,
    frames: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestLayout {
    cols: usize,
    rows: usize,
    columns: usize,
    active_panel_layout: ActiveJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    test_layouts: Vec<TestLayout>,
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Panel {
    state: ToolApprovalPanelState,
    request: ToolApprovalRequest,
    layout: ToolApprovalPanelLayout,
    /// The id given to a request that arrived without one; selections carrying it are
    /// compared as `(assigned)`, as the parity script records them.
    assigned: Option<String>,
}

impl Panel {
    fn change(&mut self, shown: &Shown) {
        self.layout = ToolApprovalPanelLayout {
            active: shown.active_panel_layout.map(ActiveJson::layout),
            columns: shown.columns,
            rows: shown.rows,
        };
        self.show(shown.request.clone());
    }

    fn show(&mut self, mut request: ToolApprovalRequest) {
        // The application gives a request its identity before showing it.
        self.assigned = request
            .request_id
            .is_none()
            .then(|| tool_approval_request_id(&mut request));
        self.request = request;
    }
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        _focused: bool,
        _focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        let props = ToolApprovalPanelProps {
            request: &rendered.request,
        };
        self.state
            .input(&rendered.state, input, key, &props, &rendered.layout)
            .into_iter()
            .map(|action| match action {
                ToolApprovalPanelAction::Select(mut selection) => {
                    if self.assigned.as_deref() == Some(selection.request_id.as_str()) {
                        selection.request_id = "(assigned)".to_string();
                    }
                    serde_json::to_value(selection).expect("a selection serializes")
                }
            })
            .collect()
    }
}

/// What a recorded case is opened with, and what the application then shows in its place.
#[derive(Deserialize, Serialize)]
struct Opening {
    #[serde(flatten)]
    shown: Shown,
    changes: Vec<Change>,
}

#[derive(Deserialize, Serialize)]
struct Change {
    /// The step the change comes before.
    before: usize,
    #[serde(flatten)]
    shown: Shown,
}

fn open(shown: &Shown) -> Panel {
    let mut panel = Panel {
        state: ToolApprovalPanelState::default(),
        request: shown.request.clone(),
        layout: ToolApprovalPanelLayout {
            active: None,
            columns: 0,
            rows: 0,
        },
        assigned: None,
    };
    panel.change(shown);
    panel
}

/// What a person could notice changing.
fn state(panel: &Panel) -> Value {
    let props = ToolApprovalPanelProps {
        request: &panel.request,
    };
    let shown = tool_approval_geometry(&props, &panel.state, &panel.layout);
    let ids: Vec<&str> = shown
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect();
    let request = if panel.assigned.as_deref() == Some(shown.request_id.as_str()) {
        "(assigned)"
    } else {
        &shown.request_id
    };
    json!({
        "request": request,
        "choices": ids,
        "selected": ids.get(shown.selected),
        "scroll": shown.offset,
        "answered": panel.state.has_answered(&shown.request_id),
    })
}

/// Each selection with the answer it gives the request on screen. An action the request does
/// not offer, or none, denies.
fn answers(panel: &Panel, calls: Vec<Value>) -> Vec<Value> {
    let actions = tool_approval_actions(&panel.request);
    calls
        .into_iter()
        .map(|mut call| {
            let decision = actions
                .iter()
                .find(|action| call["actionId"] == action.id.as_str())
                .map_or(ToolApprovalDecision::Deny, |action| action.decision);
            call["answer"] = json!(decision);
            call
        })
        .collect()
}

fn draw(panel: &Panel, theme_name: &str) -> ubume_layout::Element {
    view(
        &ToolApprovalPanelProps {
            request: &panel.request,
        },
        &panel.state,
        theme(theme_name),
        &panel.layout,
    )
}

#[test]
fn tool_approval_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_tool_approval_panel.json");
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let shown = Shown {
            request: case.request.clone(),
            rows: case.rows,
            columns: case.columns,
            active_panel_layout: case.active_panel_layout,
        };
        let mut panel = open(&shown);
        let mut columns = case.columns;
        let mut changes = Vec::new();
        let mut steps = Vec::new();
        let opened = state(&panel);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &draw(&panel, &case.theme),
            columns,
            &case.initial.frame,
        );
        let mut ink = InkInput::new();
        for (index, step) in case.frames.iter().enumerate() {
            if let Some(rerender) = &step.rerender {
                panel.change(rerender);
                columns = rerender.columns;
                changes.push(json!({ "before": index }));
                let change = changes.last_mut().expect("just pushed");
                for (key, value) in json!(rerender).as_object().expect("an object") {
                    change[key] = value.clone();
                }
            }
            let calls = ink.step(&mut panel, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &draw(&panel, &case.theme),
                columns,
                &step.frame,
            );
            steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: answers(&panel, step.calls.clone()),
                state: state(&panel),
            });
        }
        let mut props = json!(shown);
        props["changes"] = json!(changes);
        recorded.push(KeyCase {
            case: what(""),
            props,
            calls: Vec::new(),
            state: opened,
            steps,
        });
    }
    report.finish("panels_work_tool_approval_panel");
    let mut snapshots = Snapshots::new("ui/tool_approval_panel");
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    type_the_recording_again();
}

/// Needs no golden, and stays when the frames go.
fn type_the_recording_again() {
    rerun_keys("ui/tool_approval_panel", "keys", |case| {
        let opening: Opening = serde_json::from_value(case.props.clone()).expect("an opening");
        let mut panel = open(&opening.shown);
        let mut ink = InkInput::new();
        let mut index = 0;
        case.rerun((Vec::new(), state(&panel)), |step| {
            if let Some(change) = opening.changes.iter().find(|change| change.before == index) {
                panel.change(&change.shown);
            }
            index += 1;
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            (answers(&panel, calls), state(&panel))
        })
    });
}

// Which answer every key gives a prompt that has just opened, and which keys answer nothing.
// The reference's recording holds only the keys its tests type, so this one is Ubume's own.

mod every_key {
    use super::{InkInput, Shown, answers, open, state};
    use serde_json::{Value, json};
    use ubume_core::providers::types::ToolApprovalRequest;
    use ubume_testkit::{KeyCase, KeyStep, Snapshots};

    /// The requests the keys are typed into. The recording names them.
    fn request(name: &str) -> ToolApprovalRequest {
        let mut request = json!({
            "requestId": "request-a",
            "tool": "Bash",
            "signature": "Bash:x",
            "command": "ls",
            "paths": [],
            "kind": "command",
        });
        match name {
            "three choices" => {}
            "twelve choices" => {
                let choices: Vec<Value> = (1..=12)
                    .map(|number| {
                        let decision = if number == 12 { "deny" } else { "allow-once" };
                        json!({ "id": format!("choice-{number}"), "label": "Choice", "decision": decision })
                    })
                    .collect();
                request["actions"] = json!(choices);
            }
            "no choices" => request["actions"] = json!([]),
            other => panic!("no request named {other}"),
        }
        serde_json::from_value(request).expect("a request")
    }

    /// Every byte a key can send by itself, every printable one with Alt, the named keys,
    /// and input that is not one key press.
    fn chunks() -> Vec<String> {
        let mut chunks: Vec<String> = (0u8..=0x7f)
            .map(|byte| char::from(byte).to_string())
            .collect();
        chunks.extend((b' '..=b'~').map(|byte| format!("\u{1b}{}", char::from(byte))));
        let named = [
            // Alt with Return, Backspace and Escape.
            "\u{1b}\r",
            "\u{1b}\u{7f}",
            "\u{1b}\u{1b}",
            // Arrows, plain, as an application sends them and with Ctrl.
            "\u{1b}[A",
            "\u{1b}[B",
            "\u{1b}[C",
            "\u{1b}[D",
            "\u{1b}OA",
            "\u{1b}OB",
            "\u{1b}[1;5A",
            "\u{1b}[1;5B",
            // Shift+Tab, Home, End, Insert, Delete, Page Up and Down, F1 to F12.
            "\u{1b}[Z",
            "\u{1b}[H",
            "\u{1b}[F",
            "\u{1b}[2~",
            "\u{1b}[3~",
            "\u{1b}[5~",
            "\u{1b}[6~",
            "\u{1b}OP",
            "\u{1b}OQ",
            "\u{1b}OR",
            "\u{1b}OS",
            "\u{1b}[15~",
            "\u{1b}[17~",
            "\u{1b}[18~",
            "\u{1b}[19~",
            "\u{1b}[20~",
            "\u{1b}[21~",
            "\u{1b}[23~",
            "\u{1b}[24~",
            // The kitty keyboard protocol: Escape, Return with Shift and with Ctrl, 1 with
            // Ctrl, and 1 and Return being let go.
            "\u{1b}[27u",
            "\u{1b}[13;2u",
            "\u{1b}[13;5u",
            "\u{1b}[49;5u",
            "\u{1b}[49;1:3u",
            "\u{1b}[13;1:3u",
            // The terminal's own reports: focus and the mouse.
            "\u{1b}[I",
            "\u{1b}[O",
            "\u{1b}[<0;3;4M",
            "\u{1b}[<64;3;4M",
            // Pasted text.
            "\u{1b}[200~1\u{1b}[201~",
            "\u{1b}[200~3\u{1b}[201~",
            "\u{1b}[200~\r\u{1b}[201~",
            "\u{1b}[200~12\u{1b}[201~",
            "\u{1b}[200~yes\n\u{1b}[201~",
            // Several characters at once.
            "11",
            "12",
            "31",
            "1\r",
            "\r1",
            "\r\r",
            "\n\r",
            "y\r",
            "no",
            "jj\r",
            "\u{1b}[B\r",
            "\u{1b}[B\u{1b}[B\r",
            // Digits that are not ASCII.
            "１",
            "١",
            "¹",
        ];
        chunks.extend(named.map(str::to_string));
        chunks
    }

    /// What is typed one chunk after the other, with the pause after each.
    const SEQUENCES: [(&str, &[(&str, u64)]); 8] = [
        (
            "down, down, return",
            &[("\u{1b}[B", 0), ("\u{1b}[B", 0), ("\r", 0)],
        ),
        (
            "tab past the end, return",
            &[("\t", 0), ("\t", 0), ("\t", 0), ("\r", 0)],
        ),
        ("down, up, return", &[("j", 0), ("k", 0), ("\r", 0)]),
        ("return twice", &[("\r", 0), ("\r", 0)]),
        ("escape, then 1", &[("\u{1b}", 60), ("1", 0)]),
        ("1, then escape", &[("1", 0), ("\u{1b}", 60)]),
        (
            "an arrow split within the wait for escape",
            &[("\u{1b}", 5), ("[B", 60)],
        ),
        ("an arrow split after it", &[("\u{1b}", 60), ("[B", 60)]),
    ];

    fn typed(name: &str, label: String, keys: &[(&str, u64)]) -> KeyCase {
        let mut panel = open(&Shown {
            request: request(name),
            rows: 30,
            columns: 100,
            active_panel_layout: None,
        });
        let opened = state(&panel);
        let mut ink = InkInput::new();
        let steps = keys
            .iter()
            .map(|&(keys, wait)| {
                let calls = ink.step(&mut panel, Some(keys), wait as f64);
                KeyStep {
                    keys: Some(keys.to_string()),
                    wait,
                    calls: answers(&panel, calls),
                    state: state(&panel),
                }
            })
            .collect();
        KeyCase {
            case: format!("{name}: {label}"),
            props: json!({ "request": name, "rows": 30, "columns": 100 }),
            calls: Vec::new(),
            state: opened,
            steps,
        }
    }

    #[test]
    fn every_key_gives_the_recorded_answer_or_none() {
        let mut cases = Vec::new();
        for name in ["three choices", "twelve choices", "no choices"] {
            for chunk in chunks() {
                cases.push(typed(name, format!("{chunk:?}"), &[(&chunk, 60)]));
            }
            for (label, keys) in SEQUENCES {
                cases.push(typed(name, label.to_string(), keys));
            }
        }
        // Whatever the recording says: one prompt is answered once at most.
        for case in &cases {
            let given: usize = case.steps.iter().map(|step| step.calls.len()).sum();
            assert!(given <= 1, "{} answered {given} times", case.case);
        }
        let mut snapshots = Snapshots::new("ui/tool_approval_panel/every_key");
        snapshots.keys("every_key", &cases);
        snapshots.finish();
    }
}

// The colocated reference tests, `ToolApprovalPanel.test.tsx`. AppShell is not part of this
// package, so the prompt is drawn alone inside the panel box AppShell gives it at each size
// (recorded from the reference in the golden's `testLayouts`).

mod reference {
    use super::panel_support::theme;
    use super::{ActiveJson, Golden};
    use ubume_core::providers::tool_approval::selected_tool_approval_action;
    use ubume_core::providers::types::{
        ToolApprovalAction, ToolApprovalDecision, ToolApprovalKind, ToolApprovalRequest,
        ToolApprovalResult, ToolApprovalSelection,
    };
    use ubume_layout::render_to_string;
    use ubume_term::input::parse_input;
    use ubume_testkit::load_golden;
    use ubume_ui::panels::tool_approval_panel::{
        ToolApprovalPanelAction, ToolApprovalPanelLayout, ToolApprovalPanelProps,
        ToolApprovalPanelState, view,
    };

    fn command() -> ToolApprovalRequest {
        ToolApprovalRequest {
            request_id: Some("request-a".into()),
            tool_use_id: None,
            actions: None,
            restriction: None,
            details: None,
            tool: "Bash".into(),
            signature: "Bash:x".into(),
            command: Some("cp \"/home/k9-vortex/Development/1-JavaScript/23-Ubume Minecraft tester/2-Claude/src/worldgen.js\" /tmp/vox-test/src/ && cd /tmp/vox-test && node dist.mjs 2>&1 | sed -n '5,14p'".into()),
            paths: vec![],
            description: Some("Recheck biome distribution after threshold change".into()),
            allow_for_run: None,
            provider: Some("Claude Code".into()),
            workspace: Some("/home/me/project".into()),
            kind: Some(ToolApprovalKind::Command),
            outside_workspace: None,
            reason: Some("Command is not read-only".into()),
        }
    }

    fn layout(cols: usize, rows: usize) -> (usize, ToolApprovalPanelLayout) {
        let golden: Golden = load_golden("ui", "panels_work_tool_approval_panel.json");
        let found = golden
            .test_layouts
            .iter()
            .find(|layout| layout.cols == cols && layout.rows == rows)
            .unwrap_or_else(|| panic!("no recorded layout for {cols}x{rows}"));
        (
            found.columns,
            ToolApprovalPanelLayout {
                active: Some(ActiveJson::layout(found.active_panel_layout)),
                columns: found.columns,
                rows,
            },
        )
    }

    struct Harness {
        request: ToolApprovalRequest,
        state: ToolApprovalPanelState,
        columns: usize,
        layout: ToolApprovalPanelLayout,
        selections: Vec<ToolApprovalSelection>,
    }

    impl Harness {
        fn new(request: ToolApprovalRequest, cols: usize, rows: usize) -> Harness {
            let (columns, layout) = layout(cols, rows);
            Harness {
                request,
                state: ToolApprovalPanelState::default(),
                columns,
                layout,
                selections: Vec::new(),
            }
        }

        fn frame(&self) -> String {
            let element = view(
                &ToolApprovalPanelProps {
                    request: &self.request,
                },
                &self.state,
                theme("mono"),
                &self.layout,
            );
            ubume_text::ansi::strip(&render_to_string(&element, self.columns)).into_owned()
        }

        /// One stdin chunk: every key in it is handled against the prompt as last drawn.
        fn press(&mut self, chunk: &str) {
            let rendered = self.state.clone();
            let mut parser = ubume_term::input::InputParser::new();
            let mut events: Vec<String> = parser
                .push_text(chunk, 0.0)
                .into_iter()
                .map(|event| event.text().to_string())
                .collect();
            events.extend(
                parser
                    .flush_due(1_000.0)
                    .map(|event| event.text().to_string()),
            );
            for event in events {
                let parsed = parse_input(&event);
                let props = ToolApprovalPanelProps {
                    request: &self.request,
                };
                for action in
                    self.state
                        .input(&rendered, &parsed.input, &parsed.key, &props, &self.layout)
                {
                    let ToolApprovalPanelAction::Select(selection) = action;
                    self.selections.push(selection);
                }
            }
        }

        fn update(&mut self, request: ToolApprovalRequest, cols: usize, rows: usize) {
            let (columns, layout) = layout(cols, rows);
            self.request = request;
            self.columns = columns;
            self.layout = layout;
        }

        fn decision(&self) -> ToolApprovalDecision {
            self.selections
                .last()
                .and_then(|selection| {
                    selected_tool_approval_action(
                        &self.request,
                        &ToolApprovalResult::Selection(selection.clone()),
                    )
                })
                .map_or(ToolApprovalDecision::Deny, |action| action.decision)
        }
    }

    fn native(count: usize) -> Vec<ToolApprovalAction> {
        (0..count)
            .map(|i| ToolApprovalAction {
                id: format!("native-{}", 100 + i),
                label: format!("Native choice {}", i + 1),
                decision: ToolApprovalDecision::AllowOnce,
            })
            .collect()
    }

    #[test]
    fn all_claude_decisions_title_selection_and_help_survive_every_size() {
        for (columns, rows) in [(60, 16), (80, 24), (100, 22), (120, 30), (160, 40)] {
            let mut h = Harness::new(command(), columns, rows);
            let frame = h.frame();
            assert!(frame.contains("CLAUDE CODE PERMISSION"), "{frame}");
            assert!(frame.contains("> 1. Allow once"), "{frame}");
            assert!(
                frame.contains("2. Allow this exact action for this run"),
                "{frame}"
            );
            assert!(frame.contains("3. Deny"), "{frame}");
            assert!(frame.contains("Esc deny"), "{frame}");
            assert!(frame.split('\n').count() <= rows);
            for line in frame.split('\n') {
                assert!(ubume_text::width(line) <= columns, "{line}");
            }
            h.press("1");
            assert_eq!(h.decision(), ToolApprovalDecision::AllowOnce);
        }
    }

    #[test]
    fn native_actions_use_sequential_rows_and_exact_ids() {
        for count in [1, 2, 3, 6, 12] {
            let actions = native(count);
            let request = ToolApprovalRequest {
                actions: Some(actions.clone()),
                ..command()
            };
            let mut h = Harness::new(request, 60, 16);
            let frame = h.frame();
            assert!(frame.contains("> 1. Native choice 1"), "{frame}");
            let help = if count == 1 {
                "Enter or 1 select".to_string()
            } else {
                format!("Enter or 1–{} select", count.min(9))
            };
            assert!(frame.contains(&help), "{frame}");
            for _ in 1..count {
                h.press("j");
            }
            let frame = h.frame();
            assert!(
                frame.contains(&format!("> {count}. Native choice {count}")),
                "{frame}"
            );
            h.press("\r");
            assert_eq!(
                h.selections,
                vec![ToolApprovalSelection {
                    request_id: "request-a".into(),
                    action_id: Some(actions[count - 1].id.clone()),
                }]
            );
        }
    }

    #[test]
    fn filtered_run_scope_becomes_allow_once_and_deny_including_numeric_dispatch() {
        let mut h = Harness::new(
            ToolApprovalRequest {
                allow_for_run: Some(false),
                ..command()
            },
            100,
            22,
        );
        let frame = h.frame();
        assert!(frame.contains("1. Allow once"));
        assert!(frame.contains("2. Deny"));
        assert!(!frame.contains("3."));
        assert!(frame.contains("Enter or 1–2"));
        h.press("3");
        assert!(h.selections.is_empty());
        h.press("2");
        assert_eq!(h.decision(), ToolApprovalDecision::Deny);
    }

    #[test]
    fn navigation_clamps_and_enter_confirms_the_visible_choice() {
        for (keys, expected) in [("\u{1b}[B", 2), ("j", 2), ("k", 1), ("\u{1b}[A", 1)] {
            let mut h = Harness::new(command(), 100, 22);
            h.press(keys);
            let frame = h.frame();
            assert!(
                frame.contains(&format!("> {expected}.")),
                "{keys:?}\n{frame}"
            );
            h.press("\r");
            let want = if expected == 1 {
                "allow-once"
            } else {
                "allow-for-run"
            };
            assert_eq!(h.selections[0].action_id.as_deref(), Some(want));
            h.press("\r");
            assert_eq!(h.selections.len(), 1);
        }
    }

    #[test]
    fn resize_preserves_selection_reflows_evidence_and_never_responds_a_new_request_resets() {
        let mut h = Harness::new(command(), 100, 22);
        h.press("j");
        for (cols, rows) in [(60, 16), (160, 40), (80, 24), (100, 22)] {
            h.update(command(), cols, rows);
            let frame = h.frame();
            assert!(frame.contains("> 2. Allow this exact action"), "{frame}");
            assert!(h.selections.is_empty());
        }
        h.update(
            ToolApprovalRequest {
                request_id: Some("request-b".into()),
                ..command()
            },
            100,
            22,
        );
        assert!(h.frame().contains("> 1. Allow once"));
        h.press("\u{1b}");
        assert_eq!(
            h.selections,
            vec![ToolApprovalSelection {
                request_id: "request-b".into(),
                action_id: None,
            }]
        );
    }

    #[test]
    fn long_evidence_has_accessible_final_arguments_and_scroll_instructions() {
        let mut h = Harness::new(
            ToolApprovalRequest {
                command: Some(format!("{} FINAL_ARGUMENT", "雪👩🏽‍💻é".repeat(200))),
                description: Some("description\nsecond line".into()),
                workspace: None,
                reason: None,
                ..command()
            },
            60,
            16,
        );
        assert!(h.frame().contains("PgUp/PgDn"));
        h.press("\u{1b}[F");
        let frame = h.frame();
        assert!(frame.contains("FINAL_ARGUMENT"), "{frame}");
        assert!(frame.contains("1. Allow once"));
        h.press("\u{1b}[H");
        assert!(h.frame().contains("Claude Code wants to"));
        assert!(h.selections.is_empty());
    }

    #[test]
    fn empty_or_malformed_options_render_safe_unavailable_state() {
        let duplicate = vec![
            ToolApprovalAction {
                id: "duplicate".into(),
                label: "One".into(),
                decision: ToolApprovalDecision::AllowOnce,
            },
            ToolApprovalAction {
                id: "duplicate".into(),
                label: "Two".into(),
                decision: ToolApprovalDecision::Deny,
            },
        ];
        for actions in [vec![], duplicate] {
            let mut h = Harness::new(
                ToolApprovalRequest {
                    actions: Some(actions),
                    ..command()
                },
                100,
                22,
            );
            assert!(h.frame().contains("No supported actions"));
            h.press("1");
            assert!(h.selections.is_empty());
            h.press("\r");
            assert_eq!(h.selections[0].action_id, None);
        }
    }

    #[test]
    fn a_batched_return_burst_confirms_exactly_once() {
        let mut h = Harness::new(command(), 100, 22);
        h.press("\r\r");
        assert_eq!(
            h.selections,
            vec![ToolApprovalSelection {
                request_id: "request-a".into(),
                action_id: Some("allow-once".into()),
            }]
        );
    }

    #[test]
    fn an_exceptionally_long_native_label_stays_fully_accessible_in_details() {
        let mut h = Harness::new(
            ToolApprovalRequest {
                actions: Some(vec![ToolApprovalAction {
                    id: "long".into(),
                    decision: ToolApprovalDecision::AllowOnce,
                    label: format!("{}EXACT_SCOPE_END", "Detailed native scope ".repeat(50)),
                }]),
                ..command()
            },
            60,
            16,
        );
        h.press("\u{1b}[F");
        assert!(h.frame().contains("EXACT_SCOPE_END"), "{}", h.frame());
        assert!(h.selections.is_empty());
    }
}
