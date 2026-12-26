//! Replays the resume picker goldens dumped by `parity/ui/panels_sessions_resume_picker.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key,
//! catalog answer and effect; plus the cases of the colocated reference tests
//! (`ResumePicker.test.tsx`).

mod panel_support;
mod panels_sessions_support;

use std::collections::HashMap;
use std::rc::Rc;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use panels_sessions_support::{PanelLayoutJson, catalog, host, panel_layout, zone};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::Host;
use ubume_core::workspace::conversation_store::ConversationListEntry;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::resume_picker::{
    ResumePickerAction, ResumePickerProps, ResumePickerState, view,
};
use ubume_ui::panels::resume_picker_rows::{
    BackendFilter, ExternalListScope, ResumePickerPosition, ResumePickerTab, RowEnv,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PositionJson {
    tab: String,
    scope: String,
    selected_id: Option<String>,
    backend: Option<String>,
    model: Option<String>,
    query: Option<String>,
}

impl PositionJson {
    fn to_position(&self) -> ResumePickerPosition {
        ResumePickerPosition {
            tab: ResumePickerTab::from_id(&self.tab).expect("a tab"),
            scope: ExternalListScope::from_id(&self.scope).expect("a scope"),
            selected_id: self.selected_id.clone(),
            backend: self.backend.as_deref().and_then(BackendFilter::from_id),
            model: self.model.clone(),
            query: self.query.clone(),
        }
    }
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    loading: bool,
    can_load: bool,
    convs: usize,
    select_session: bool,
    open_external: bool,
    resume_native: bool,
    continue_ext: bool,
    position_change: bool,
    dev: bool,
    position: Option<PositionJson>,
}

#[derive(Deserialize, Clone)]
struct Act {
    kind: String,
    scope: String,
    catalog: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct Step {
    act: Option<Act>,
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
    now: f64,
    catalogs: HashMap<String, Value>,
    convs: Vec<ConversationListEntry>,
    cases: Vec<Case>,
}

/// The picker with the props it was last drawn with.
#[derive(Clone)]
struct Panel {
    state: ResumePickerState,
    conversations: Vec<ConversationListEntry>,
    host: Host,
    props: PropsJson,
    row_env: RowEnv,
    layout: Option<PanelLayout>,
    catalogs: Rc<HashMap<String, Value>>,
}

fn scope_of(id: &str) -> ExternalListScope {
    ExternalListScope::from_id(id).expect("a scope")
}

impl Panel {
    fn mount(
        golden_now: f64,
        props: &PropsJson,
        offset: i32,
        conversations: Vec<ConversationListEntry>,
        layout: Option<PanelLayout>,
        catalogs: Rc<HashMap<String, Value>>,
    ) -> (Panel, Vec<Value>) {
        let position = props.position.as_ref().map(PositionJson::to_position);
        let mut panel = Panel {
            state: ResumePickerState::new(position.as_ref()),
            conversations,
            host: host(),
            props: props.clone(),
            row_env: RowEnv {
                now: golden_now,
                zone: zone(offset),
                flavor: ubume_core::path::Flavor::Posix,
            },
            layout,
            catalogs,
        };
        let calls = panel.settle();
        (panel, calls)
    }

    fn props(&self, focused: bool) -> ResumePickerProps<'_> {
        ResumePickerProps {
            loading: self.props.loading,
            conversations: &self.conversations,
            host: &self.host,
            can_load: self.props.can_load,
            has_select_session: self.props.select_session,
            has_open_external: self.props.open_external,
            has_resume_external_native: self.props.resume_native,
            has_continue_external: self.props.continue_ext,
            has_position_change: self.props.position_change,
            local_dev_channel: self.props.dev,
            row_env: self.row_env,
            focused,
        }
    }

    fn settle(&mut self) -> Vec<Value> {
        let mut state = self.state.clone();
        let actions = state.settle(&self.props(true), self.layout.as_ref());
        self.state = state;
        calls(actions)
    }

    fn act(&mut self, act: &Act) -> Vec<Value> {
        let scope = scope_of(&act.scope);
        let result = if act.kind == "resolve" {
            let name = act.catalog.as_deref().expect("a catalog name");
            Ok(catalog(&self.catalogs[name]))
        } else {
            Err(act.message.clone().unwrap_or_default())
        };
        self.state.loaded(scope, result);
        self.settle()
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

fn calls(actions: Vec<ResumePickerAction>) -> Vec<Value> {
    actions
        .into_iter()
        .map(|action| match action {
            ResumePickerAction::Load(scope) => json!(format!("load:{}", scope.id())),
            ResumePickerAction::SelectSession(session) => {
                json!(format!("selectSession:{}", session.key))
            }
            ResumePickerAction::Select(id) => json!(format!("select:{id}")),
            ResumePickerAction::OpenExternal(summary) => json!(format!("open:{}", summary.id)),
            ResumePickerAction::ResumeExternalNative(summary) => {
                json!(format!("native:{}", summary.id))
            }
            ResumePickerAction::ContinueExternal(summary) => {
                json!(format!("continue:{}", summary.id))
            }
            ResumePickerAction::Cancel => json!("cancel"),
            ResumePickerAction::PositionChange(position) => json!({"position": {
                "tab": position.tab.id(),
                "scope": position.scope.id(),
                "selectedId": position.selected_id,
                "backend": position.backend.map(BackendFilter::id),
                "model": position.model,
                "query": position.query,
            }}),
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
        // Ink's focus manager: Tab and Shift+Tab move focus to the next focusable, and this
        // picker is the only one.
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        let layout = rendered.layout;
        calls(
            self.state
                .input(&rendered.state, input, key, &props, layout.as_ref()),
        )
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.settle()
    }
}

fn replay(file: &str, name: &str) {
    let golden: Golden = load_golden("ui", file);
    let catalogs = Rc::new(golden.catalogs);
    let mut report = Report::default();
    for case in &golden.cases {
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let (mut panel, initial_calls) = Panel::mount(
            golden.now,
            &case.props,
            case.offset,
            golden.convs[..case.props.convs].to_vec(),
            case.panel_layout.as_ref().map(panel_layout),
            Rc::clone(&catalogs),
        );
        let mut ink = InkInput::new();
        report.check(
            || what("initial calls"),
            initial_calls,
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused, &case.theme),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let mut got = Vec::new();
            if let Some(act) = &step.act {
                got.extend(panel.act(act));
            }
            got.extend(ink.step(&mut panel, step.write.as_deref(), step.wait));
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
fn resume_picker_states_match_the_reference_a() {
    replay(
        "panels_sessions_resume_picker_frames_a.json",
        "panels_sessions_resume_picker_frames_a",
    );
}

#[test]
fn resume_picker_states_match_the_reference_b() {
    replay(
        "panels_sessions_resume_picker_frames_b.json",
        "panels_sessions_resume_picker_frames_b",
    );
}

#[test]
fn resume_picker_key_sequences_match_the_reference_a() {
    replay(
        "panels_sessions_resume_picker_keys_a.json",
        "panels_sessions_resume_picker_keys_a",
    );
}

#[test]
fn resume_picker_key_sequences_match_the_reference_b() {
    replay(
        "panels_sessions_resume_picker_keys_b.json",
        "panels_sessions_resume_picker_keys_b",
    );
}

// The cases of the colocated reference test (`ResumePicker.test.tsx`) that do not need a
// catalog of native sessions; those are covered by the goldens above.

fn conversation(id: &str, title: &str, updated: &str) -> ConversationListEntry {
    serde_json::from_value(json!({
        "version": 1, "id": id, "title": title, "createdAt": "", "updatedAt": updated,
        "providerId": "local", "modelId": "Ornith-1.5-35B-A3B-Q4_K_M", "backendKind": null,
        "messageCount": 9
    }))
    .expect("a conversation")
}

fn quick_props(can_load: bool) -> PropsJson {
    PropsJson {
        loading: false,
        can_load,
        convs: 0,
        select_session: false,
        open_external: false,
        resume_native: false,
        continue_ext: false,
        position_change: false,
        dev: false,
        position: None,
    }
}

fn plain(panel: &Panel, columns: usize) -> Vec<String> {
    let ansi = ubume_layout::render_to_string(&panel.draw(true, "purple"), columns);
    let rows = ansi.split('\n').count() as u16;
    ubume_testkit::Grid::from_ansi(&ansi, columns as u16, rows).text()
}

#[test]
fn keeps_its_side_borders_aligned_for_pasted_titles_at_different_widths() {
    let conversations = vec![conversation(
        "chat_paste",
        "[Pasted Content 22,703 chars]",
        "not a date",
    )];
    for columns in [60, 80, 100, 120] {
        let layout = PanelLayout {
            mode: ubume_ui::layout::LayoutMode::Compact,
            available_rows: 12,
            available_cols: columns - 4,
        };
        let (panel, _) = Panel::mount(
            0.0,
            &quick_props(true),
            0,
            conversations.clone(),
            Some(layout),
            Rc::new(HashMap::new()),
        );
        let lines = plain(&panel, columns);
        assert_eq!(lines.len(), 6, "{columns}: {lines:?}");
        assert!(lines.join("\n").contains("[Pasted Content 22,703 chars]"));
        for line in &lines {
            assert_eq!(
                ubume_text::width(line),
                columns,
                "misaligned border at {columns} columns: {line}"
            );
        }
        for line in &lines[1..lines.len() - 1] {
            assert!(line.starts_with("│ ") && line.ends_with(" │"), "{line}");
        }
    }
}

#[test]
fn large_resume_lists_never_exceed_their_panel_budget_including_tiny_heights() {
    let conversations: Vec<ConversationListEntry> = (0..1000)
        .map(|index| {
            conversation(
                &format!("chat_{index}"),
                &format!("Long title {index} {}", "界".repeat(60)),
                "2026-10-20T00:00:00Z",
            )
        })
        .collect();
    for columns in [60, 80, 100, 120, 160, 200] {
        for rows in [1, 2, 3, 4, 5, 8, 12, 20] {
            let layout = PanelLayout {
                mode: ubume_ui::layout::LayoutMode::Compact,
                available_rows: rows,
                available_cols: columns,
            };
            let (panel, _) = Panel::mount(
                0.0,
                &quick_props(false),
                0,
                conversations.clone(),
                Some(layout),
                Rc::new(HashMap::new()),
            );
            let lines = plain(&panel, columns);
            assert!(
                lines.len() <= rows,
                "{columns}x{rows} rendered {} rows",
                lines.len()
            );
            assert!(lines.iter().all(|line| ubume_text::width(line) <= columns));
        }
    }
}

#[test]
fn narrow_provider_bars_always_contain_the_active_section() {
    use ubume_ui::panels::resume_picker::visible_resume_tabs;
    let tabs = [
        ResumePickerTab::All,
        ResumePickerTab::Openai,
        ResumePickerTab::Anthropic,
        ResumePickerTab::Mistral,
        ResumePickerTab::Local,
    ];
    for tab in tabs {
        for width in [14, 25, 45, 80] {
            assert!(
                visible_resume_tabs(&tabs, tab, width).contains(&tab),
                "{tab:?} at {width}"
            );
        }
    }
}

#[test]
fn shows_loading_and_isolated_discovery_errors() {
    let layout = PanelLayout {
        mode: ubume_ui::layout::LayoutMode::Compact,
        available_rows: 12,
        available_cols: 96,
    };
    let (mut panel, calls) = Panel::mount(
        0.0,
        &quick_props(true),
        0,
        Vec::new(),
        Some(layout),
        Rc::new(HashMap::new()),
    );
    assert_eq!(calls, vec![json!("load:workspace")]);
    assert!(
        plain(&panel, 100)
            .join("\n")
            .contains("Loading saved sessions")
    );
    panel.state.loaded(
        ExternalListScope::Workspace,
        Ok(ubume_core::session::session_catalog::SessionCatalogResult {
            sessions: Vec::new(),
            errors: vec!["vibe: store locked".into()],
        }),
    );
    panel.settle();
    assert!(plain(&panel, 100).join("\n").contains("store locked"));
}

#[test]
fn an_answer_after_unmount_is_dropped() {
    let (mut panel, _) = Panel::mount(
        0.0,
        &quick_props(true),
        0,
        Vec::new(),
        None,
        Rc::new(HashMap::new()),
    );
    panel.state.unmount();
    panel.state.loaded(
        ExternalListScope::Workspace,
        Ok(ubume_core::session::session_catalog::SessionCatalogResult {
            sessions: Vec::new(),
            errors: vec!["late".into()],
        }),
    );
    panel.settle();
    assert!(!plain(&panel, 100).join("\n").contains("late"));
}
