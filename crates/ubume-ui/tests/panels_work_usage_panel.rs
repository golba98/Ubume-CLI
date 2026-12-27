//! Replays the usage panel goldens dumped by `parity/ui/panels_work_usage_panel.ts`: every
//! frame the reference's Ink drew, cell for cell, and the callbacks after every key.
//!
//! What the keys do is also recorded apart from the look, in `snapshots/ui/usage_panel`: how
//! far the body is scrolled and whether the panel holds the focus.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ubume_core::time::Zone;
use ubume_core::usage::types::ProviderUsageSnapshot;
use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::usage_panel::{
    UsagePanelAction, UsagePanelProps, UsagePanelState, usage_panel_geometry, view,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewJson {
    scope_key: String,
    snapshot: Option<ProviderUsageSnapshot>,
    origin: Option<String>,
    in_flight: bool,
    last_error: Option<String>,
    next_refresh_at: f64,
}

impl ViewJson {
    fn to_view(&self) -> UsageViewState {
        UsageViewState {
            scope_key: self.scope_key.clone(),
            snapshot: self.snapshot.clone(),
            origin: self.origin.as_deref().and_then(UsageOrigin::from_id),
            in_flight: self.in_flight,
            last_error: self.last_error.clone(),
            next_refresh_at: self.next_refresh_at,
        }
    }
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PanelLayoutJson {
    mode: String,
    available_rows: usize,
    available_cols: usize,
}

fn panel_layout(json: &PanelLayoutJson) -> PanelLayout {
    PanelLayout {
        mode: match json.mode.as_str() {
            "compact" => LayoutMode::Compact,
            "regular" => LayoutMode::Regular,
            _ => LayoutMode::Expanded,
        },
        available_rows: json.available_rows,
        available_cols: json.available_cols,
    }
}

/// What the panel is opened with.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Opening {
    view: Value,
    panel_layout: Option<PanelLayoutJson>,
    refresh_available_at: f64,
    now: f64,
    zone_minutes: i32,
}

fn open(opening: &Opening) -> Panel {
    let shown = ViewJson::deserialize(&opening.view).expect("a usage view");
    let mut panel = Panel {
        state: UsagePanelState::default(),
        view: shown.to_view(),
        refresh_available_at: opening.refresh_available_at,
        zone: Zone::fixed_minutes(opening.zone_minutes),
        layout: opening.panel_layout.as_ref().map(panel_layout),
        focused: true,
    };
    panel.state.mount(opening.now);
    panel
}

/// What a person could notice changing.
fn state(panel: &Panel) -> Value {
    let shown = usage_panel_geometry(&panel.props(), &panel.state, panel.layout.as_ref());
    json!({ "scroll": shown.visible_offset, "focused": panel.focused })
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
    view: Value,
    refresh_available_at: f64,
    now: f64,
    offset: i32,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Panel {
    state: UsagePanelState,
    view: UsageViewState,
    refresh_available_at: f64,
    zone: Zone,
    layout: Option<PanelLayout>,
    focused: bool,
}

impl Panel {
    fn props(&self) -> UsagePanelProps<'_> {
        UsagePanelProps {
            view: &self.view,
            refresh_available_at: self.refresh_available_at,
            zone: self.zone,
            focused: self.focused,
        }
    }
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        _focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        let props = UsagePanelProps {
            focused,
            ..rendered.props()
        };
        let layout = self.layout;
        self.state
            .input(&rendered.state, input, key, &props, layout.as_ref())
            .into_iter()
            .map(|action| match action {
                UsagePanelAction::Refresh => json!("refresh"),
                UsagePanelAction::Close => json!("close"),
            })
            .collect()
    }
}

#[test]
fn usage_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_usage_panel.json");
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let opening = Opening {
            view: case.view.clone(),
            panel_layout: case.panel_layout.clone(),
            refresh_available_at: case.refresh_available_at,
            now: case.now,
            zone_minutes: case.offset,
        };
        let mut panel = open(&opening);
        let theme = theme(&case.theme);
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
            &view(&panel.props(), &panel.state, theme, panel.layout.as_ref()),
            case.columns,
            &case.initial.frame,
        );
        let mut ink = InkInput::new();
        let opened = state(&panel);
        let mut steps = Vec::new();
        for (index, step) in case.frames.iter().enumerate() {
            let calls = ink.step(&mut panel, step.write.as_deref(), step.wait);
            panel.focused = ink.focused;
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(&panel.props(), &panel.state, theme, panel.layout.as_ref()),
                case.columns,
                &step.frame,
            );
            steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: step.calls.clone(),
                state: state(&panel),
            });
        }
        recorded.push(KeyCase {
            case: what(""),
            props: json!(opening),
            calls: Vec::new(),
            state: opened,
            steps,
        });
    }
    report.finish("panels_work_usage_panel");
    let mut snapshots = Snapshots::new("ui/usage_panel");
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    type_the_recording_again();
}

/// Needs no golden, and stays when the frames go.
fn type_the_recording_again() {
    rerun_keys("ui/usage_panel", "keys", |case| {
        let opening: Opening = serde_json::from_value(case.props.clone()).expect("an opening");
        let mut panel = open(&opening);
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), state(&panel)), |step| {
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            panel.focused = ink.focused;
            (calls, state(&panel))
        })
    });
}

// The colocated reference tests, `UsagePanel.test.tsx`.

mod reference {
    use super::panel_support::theme;
    use ubume_core::time::Zone;
    use ubume_core::usage::types::{
        ProviderUsageSnapshot, UsageAccount, UsageBillingMode, UsageFact, UsageFactTone,
        UsageFreshness, UsageLimit, UsageLimitState, UsageLink, UsageStatus, UsageUnit,
    };
    use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
    use ubume_layout::render_to_string;
    use ubume_term::input::{Key, parse_input};
    use ubume_ui::layout::{
        AppLayoutBudgetParams, LayoutMode, PanelLayout, compute_app_layout_budget,
    };
    use ubume_ui::panels::usage_panel::{UsagePanelAction, UsagePanelProps, UsagePanelState, view};

    const NOW: f64 = 1_791_547_200_000.0; // 2026-10-09T12:00:00Z
    const HOUR: f64 = 3_600_000.0;
    const DAY: f64 = 86_400_000.0;

    fn limit(id: &str, label: &str, used: f64, resets_at: f64) -> UsageLimit {
        UsageLimit {
            id: id.into(),
            label: label.into(),
            group: None,
            window_minutes: None,
            unit: UsageUnit::Percent,
            used: None,
            remaining: None,
            total: None,
            used_percent: Some(used),
            remaining_percent: Some(100.0 - used),
            resets_at: Some(resets_at),
            state: None,
            note: None,
        }
    }

    fn snapshot() -> ProviderUsageSnapshot {
        ProviderUsageSnapshot {
            provider_id: "anthropic".into(),
            provider_label: "Claude Code".into(),
            scope_key: "claude".into(),
            account: Some(UsageAccount {
                label: Some("dev@example.com".into()),
                plan: Some("Pro".into()),
                auth_method: Some("claude.ai".into()),
            }),
            billing_mode: UsageBillingMode::Subscription,
            status: UsageStatus::Available,
            retrieved_at: Some(NOW - 1000.0),
            freshness: UsageFreshness::Live,
            source: "Claude Code SDK control request get_usage (experimental)".into(),
            limits: vec![
                UsageLimit {
                    state: Some(UsageLimitState::Ok),
                    ..limit(
                        "five",
                        "Session limit (5-hour)",
                        62.0,
                        NOW + 2.0 * HOUR + 15.0 * 60_000.0,
                    )
                },
                UsageLimit {
                    state: Some(UsageLimitState::Ok),
                    ..limit("week", "Weekly limit (all models)", 35.0, NOW + 2.0 * DAY)
                },
            ],
            facts: vec![UsageFact {
                id: "extra".into(),
                label: "Extra usage".into(),
                value: "Off".into(),
                tone: Some(UsageFactTone::Muted),
            }],
            message: None,
            description: None,
            links: Some(vec![UsageLink {
                label: "Usage".into(),
                url: "https://claude.ai/settings/usage".into(),
            }]),
        }
    }

    fn usage_view() -> UsageViewState {
        UsageViewState {
            scope_key: "claude".into(),
            snapshot: Some(snapshot()),
            origin: Some(UsageOrigin::Live),
            in_flight: false,
            last_error: None,
            next_refresh_at: 0.0,
        }
    }

    const REGULAR: PanelLayout = PanelLayout {
        mode: LayoutMode::Regular,
        available_rows: 36,
        available_cols: 100,
    };

    /// The panel mounted at `NOW` in the purple theme, inside a terminal two columns wider
    /// than the layout budget, as the reference harness renders it.
    struct Harness {
        state: UsagePanelState,
        view: UsageViewState,
        refresh_available_at: f64,
        zone: Zone,
        layout: PanelLayout,
        calls: Vec<UsagePanelAction>,
    }

    impl Harness {
        fn new(view: UsageViewState, refresh_available_at: f64, layout: PanelLayout) -> Self {
            let mut state = UsagePanelState::default();
            state.mount(NOW);
            Harness {
                state,
                view,
                refresh_available_at,
                zone: Zone::UTC,
                layout,
                calls: Vec::new(),
            }
        }

        fn props(&self) -> UsagePanelProps<'_> {
            UsagePanelProps {
                view: &self.view,
                refresh_available_at: self.refresh_available_at,
                zone: self.zone,
                focused: true,
            }
        }

        fn frame(&self) -> String {
            let element = view(
                &self.props(),
                &self.state,
                theme("purple"),
                Some(&self.layout),
            );
            ubume_text::ansi::strip(&render_to_string(&element, self.layout.available_cols + 2))
                .into_owned()
        }

        fn press(&mut self, chunk: &str) {
            let parsed = parse_input(chunk);
            self.key(&parsed.input, &parsed.key);
        }

        fn key(&mut self, input: &str, key: &Key) {
            let rendered = self.state.clone();
            let view = self.view.clone();
            let props = UsagePanelProps {
                view: &view,
                refresh_available_at: self.refresh_available_at,
                zone: self.zone,
                focused: true,
            };
            let actions = self
                .state
                .input(&rendered, input, key, &props, Some(&self.layout));
            self.calls.extend(actions);
        }

        fn count(&self, action: UsagePanelAction) -> usize {
            self.calls.iter().filter(|call| **call == action).count()
        }
    }

    #[test]
    fn renders_the_active_providers_limits_account_and_controls() {
        let h = Harness::new(usage_view(), 0.0, REGULAR);
        let frame = h.frame();
        assert!(frame.contains("Usage · Claude Code"), "{frame}");
        assert!(frame.contains("Account: dev@example.com · Pro · claude.ai · Subscription"));
        assert!(frame.contains("Session limit (5-hour)"));
        let row = regex::Regex::new(
            r"Session limit \(5-hour\) +█+░+ 62% used · resets in 2h 15m \(14:15\)",
        )
        .unwrap();
        assert!(row.is_match(&frame), "{frame}");
        assert!(frame.contains("R refresh · Esc close"));
    }

    #[test]
    fn r_refreshes_esc_and_q_close() {
        let mut h = Harness::new(usage_view(), 0.0, REGULAR);
        h.press("r");
        assert_eq!(h.count(UsagePanelAction::Refresh), 1);
        h.press("q");
        h.press("\u{1b}");
        assert_eq!(h.count(UsagePanelAction::Close), 2);
    }

    #[test]
    fn refresh_is_ignored_while_a_request_is_in_flight() {
        let mut h = Harness::new(
            UsageViewState {
                in_flight: true,
                ..usage_view()
            },
            0.0,
            REGULAR,
        );
        h.press("r");
        h.press("R");
        assert_eq!(h.count(UsagePanelAction::Refresh), 0);
        let frame = h.frame();
        assert!(
            frame.contains("Usage · Claude Code · refreshing…"),
            "{frame}"
        );
        assert!(frame.contains("Checking…"));
    }

    #[test]
    fn refresh_within_the_cooldown_shows_a_countdown_instead_of_contacting_the_provider() {
        let mut h = Harness::new(
            UsageViewState {
                origin: Some(UsageOrigin::Cached),
                ..usage_view()
            },
            NOW + 12_000.0,
            REGULAR,
        );
        h.press("r");
        assert_eq!(h.count(UsagePanelAction::Refresh), 0);
        let frame = h.frame();
        assert!(frame.contains("R in 12s"), "{frame}");
        assert!(frame.contains("cached"));
    }

    #[test]
    fn short_terminals_scroll_with_the_arrow_keys_instead_of_overflowing() {
        let layout = PanelLayout {
            mode: LayoutMode::Compact,
            available_rows: 8,
            available_cols: 60,
        };
        let groups = [
            "Gemini Models",
            "Claude and GPT models",
            "Image models",
            "Agent models",
        ];
        let mut many = snapshot();
        many.limits = groups
            .iter()
            .enumerate()
            .flat_map(|(index, group)| {
                let weekly = UsageLimit {
                    group: Some((*group).into()),
                    resets_at: None,
                    ..limit(&format!("{index}w"), "Weekly Limit", 10.0, 0.0)
                };
                let hourly = UsageLimit {
                    group: Some((*group).into()),
                    resets_at: None,
                    ..limit(&format!("{index}h"), "Five Hour Limit", 0.0, 0.0)
                };
                [weekly, hourly]
            })
            .collect();
        let mut h = Harness::new(
            UsageViewState {
                snapshot: Some(many),
                ..usage_view()
            },
            0.0,
            layout,
        );
        let frame = h.frame();
        assert!(frame.contains("↑/↓ scroll"), "{frame}");
        assert!(!frame.contains("Extra usage"));
        // The footer is pinned, so freshness stays visible while the body scrolls.
        assert!(frame.contains("Checked just now"));
        for _ in 0..30 {
            h.press("\u{1b}[B");
        }
        let frame = h.frame();
        assert!(frame.contains("Extra usage: Off"), "{frame}");
    }

    #[test]
    fn narrow_panels_keep_every_line_inside_the_border() {
        let layout = PanelLayout {
            mode: LayoutMode::Compact,
            available_rows: 40,
            available_cols: 34,
        };
        let h = Harness::new(usage_view(), 0.0, layout);
        let frame = h.frame();
        let lines: Vec<&str> = frame.lines().filter(|line| line.contains('│')).collect();
        assert!(lines.len() > 5);
        for line in lines {
            assert!(ubume_text::width(line) <= 36, "{line}");
        }
    }

    fn real_layout(cols: u16, rows: u16) -> PanelLayout {
        let budget = compute_app_layout_budget(AppLayoutBudgetParams {
            cols: Some(cols),
            rows: Some(rows),
            header_rows: Some(1),
            ..AppLayoutBudgetParams::default()
        });
        PanelLayout {
            mode: budget.mode,
            available_rows: budget.active_panel_rows,
            available_cols: budget.active_panel_cols,
        }
    }

    #[test]
    fn every_codex_and_claude_limit_is_visible_without_scrolling() {
        for (cols, rows) in [(99, 22), (80, 24)] {
            let mut claude = snapshot();
            claude.limits = vec![
                limit("a", "Session limit (5-hour)", 62.0, NOW + HOUR),
                limit("b", "Weekly limit (all models)", 35.0, NOW + DAY),
                limit("c", "Weekly limit (Opus)", 12.0, NOW + DAY),
                UsageLimit {
                    state: Some(UsageLimitState::Exhausted),
                    ..limit("d", "Weekly limit (Sonnet)", 100.0, NOW + DAY)
                },
                UsageLimit {
                    group: Some("Model-specific limits".into()),
                    ..limit("e", "Weekly limit (Fable)", 18.0, NOW + DAY)
                },
            ];
            let h = Harness::new(
                UsageViewState {
                    snapshot: Some(claude),
                    ..usage_view()
                },
                NOW + 20_000.0,
                real_layout(cols, rows),
            );
            let frame = h.frame();
            for percent in ["62% used", "35% used", "12% used", "100% used", "18% used"] {
                assert!(
                    frame.contains(percent),
                    "{percent} missing at {cols}x{rows}:\n{frame}"
                );
            }
            assert!(!frame.contains("scroll"), "{frame}");
            assert!(frame.contains("Checked just now"));
            assert!(frame.contains("R in 20s · Esc close"));
        }
    }
}
