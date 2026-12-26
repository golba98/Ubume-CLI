//! Replays the tool approval prompt goldens dumped by
//! `parity/ui/panels_work_tool_approval_panel.ts`: every frame the reference's Ink drew, cell
//! for cell, and the selections after every key.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use serde::Deserialize;
use serde_json::Value;
use ubume_core::providers::tool_approval::tool_approval_request_id;
use ubume_core::providers::types::ToolApprovalRequest;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::ActivePanelLayout;
use ubume_ui::panels::tool_approval_panel::{
    ToolApprovalPanelAction, ToolApprovalPanelLayout, ToolApprovalPanelProps,
    ToolApprovalPanelState, view,
};

#[derive(Deserialize, Clone, Copy)]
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rerender {
    request: ToolApprovalRequest,
    rows: usize,
    columns: usize,
    active_panel_layout: Option<ActiveJson>,
}

#[derive(Deserialize)]
struct Step {
    rerender: Option<Rerender>,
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
    for case in &golden.cases {
        let mut panel = Panel {
            state: ToolApprovalPanelState::default(),
            request: case.request.clone(),
            layout: ToolApprovalPanelLayout {
                active: case.active_panel_layout.map(ActiveJson::layout),
                columns: case.columns,
                rows: case.rows,
            },
            assigned: None,
        };
        panel.show(case.request.clone());
        let mut columns = case.columns;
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
                panel.show(rerender.request.clone());
                columns = rerender.columns;
                panel.layout = ToolApprovalPanelLayout {
                    active: rerender.active_panel_layout.map(ActiveJson::layout),
                    columns: rerender.columns,
                    rows: rerender.rows,
                };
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
        }
    }
    report.finish("panels_work_tool_approval_panel");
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
