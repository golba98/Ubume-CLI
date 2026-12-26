//! Replays the transcript viewer goldens dumped by
//! `parity/ui/panels_sessions_external_session_viewer.ts`: every frame the reference's Ink
//! drew, cell for cell, and the callbacks after every key, load answer and re-layout; plus the
//! cases of the colocated reference test (`ExternalSessionViewer.test.tsx`).

mod panel_support;
mod panels_sessions_support;

use std::collections::HashMap;
use std::rc::Rc;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use panels_sessions_support::{PanelLayoutJson, panel_layout, zone};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::external_sessions::types::ExternalTranscriptEntry;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::external_session_viewer::{
    TranscriptContent, TranscriptViewerAction, TranscriptViewerProps, TranscriptViewerState, view,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    title: String,
    cwd: Option<String>,
    id: Option<String>,
    label: String,
    open_native: bool,
    do_continue: bool,
    continue_label: Option<String>,
}

#[derive(Deserialize, Clone)]
struct Act {
    kind: String,
    key: u64,
    content: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rerender {
    load_key: u64,
    cols: usize,
    panel_layout: PanelLayoutJson,
}

#[derive(Deserialize)]
struct Step {
    rerender: Option<Rerender>,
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
    contents: HashMap<String, Value>,
    cases: Vec<Case>,
}

fn content(value: &Value) -> TranscriptContent {
    TranscriptContent {
        entries: serde_json::from_value::<Vec<ExternalTranscriptEntry>>(value["entries"].clone())
            .expect("entries"),
        notice: value["notice"].as_str().map(str::to_string),
    }
}

/// The viewer with the props it was last drawn with.
#[derive(Clone)]
struct Panel {
    state: TranscriptViewerState,
    props: PropsJson,
    load_key: u64,
    offset: i32,
    layout: Option<PanelLayout>,
    contents: Rc<HashMap<String, Value>>,
}

impl Panel {
    fn props(&self, focused: bool) -> TranscriptViewerProps<'_> {
        TranscriptViewerProps {
            title: &self.props.title,
            cwd: self.props.cwd.as_deref(),
            id: self.props.id.as_deref(),
            label: &self.props.label,
            has_open_native: self.props.open_native,
            has_continue: self.props.do_continue,
            continue_label: self
                .props
                .continue_label
                .as_deref()
                .unwrap_or("continue here"),
            load_key: self.load_key,
            zone: zone(self.offset),
            focused,
        }
    }

    fn settle(&mut self) -> Vec<Value> {
        let actions = {
            let props = self.props(true);
            let mut state = self.state.clone();
            let actions = state.settle(&props);
            self.state = state;
            actions
        };
        calls(actions)
    }

    fn act(&mut self, act: &Act) -> Vec<Value> {
        let result = if act.kind == "resolve" {
            Ok(content(
                &self.contents[act.content.as_deref().expect("content")],
            ))
        } else {
            Err(act.message.clone().unwrap_or_default())
        };
        self.state.loaded(act.key, result);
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

fn calls(actions: Vec<TranscriptViewerAction>) -> Vec<Value> {
    actions
        .into_iter()
        .map(|action| match action {
            TranscriptViewerAction::Load(key) => json!(format!("load:{key}")),
            TranscriptViewerAction::Back => json!("back"),
            TranscriptViewerAction::OpenNative => json!("native"),
            TranscriptViewerAction::Continue => json!("continue"),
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
    let contents = Rc::new(golden.contents);
    let mut report = Report::default();
    for case in &golden.cases {
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let mut panel = Panel {
            state: TranscriptViewerState::new(),
            props: case.props.clone(),
            load_key: 0,
            offset: case.offset,
            layout: case.panel_layout.as_ref().map(panel_layout),
            contents: Rc::clone(&contents),
        };
        let initial_calls = panel.settle();
        let mut columns = case.columns;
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
            columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let mut got = Vec::new();
            if let Some(rerender) = &step.rerender {
                panel.layout = Some(panel_layout(&rerender.panel_layout));
                panel.load_key = rerender.load_key;
                columns = ubume_ui::layout::content_width(Some(rerender.cols as u16));
                got.extend(panel.settle());
            }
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
                columns,
                &step.frame,
            );
        }
    }
    report.finish(name);
}

#[test]
fn transcript_viewer_states_match_the_reference_a() {
    replay(
        "panels_sessions_external_session_viewer_frames_a.json",
        "panels_sessions_external_session_viewer_frames_a",
    );
}

#[test]
fn transcript_viewer_states_match_the_reference_b() {
    replay(
        "panels_sessions_external_session_viewer_frames_b.json",
        "panels_sessions_external_session_viewer_frames_b",
    );
}

#[test]
fn transcript_viewer_key_sequences_match_the_reference() {
    replay(
        "panels_sessions_external_session_viewer_keys.json",
        "panels_sessions_external_session_viewer_keys",
    );
}

// The cases of the colocated reference test (`ExternalSessionViewer.test.tsx`).

fn demo_content() -> TranscriptContent {
    TranscriptContent {
        entries: serde_json::from_value(json!([
            { "id": "e0", "kind": "user", "title": "You", "text": "List the files please" },
            { "id": "e1", "kind": "tool", "title": "Bash · List files", "text": "ls -la\n\nsecret-output.txt" },
            { "id": "e2", "kind": "assistant", "title": "Claude", "text": "There is one file." }
        ]))
        .expect("entries"),
        notice: None,
    }
}

/// A mounted viewer driven one key at a time, drawing after every key.
struct Bench {
    panel: Panel,
    log: Vec<String>,
}

impl Bench {
    fn mount(content: Result<TranscriptContent, String>) -> Bench {
        let mut panel = Panel {
            state: TranscriptViewerState::new(),
            props: PropsJson {
                title: "Claude Code · Fix flaky test".into(),
                cwd: Some("/work/app".into()),
                id: Some("abc-123".into()),
                label: "Claude Code".into(),
                open_native: true,
                do_continue: true,
                continue_label: None,
            },
            load_key: 1,
            offset: 0,
            layout: Some(PanelLayout {
                mode: ubume_ui::layout::LayoutMode::Compact,
                available_rows: 20,
                available_cols: 96,
            }),
            contents: Rc::new(HashMap::new()),
        };
        let mut log: Vec<String> = Vec::new();
        for call in panel.settle() {
            log.push(call.as_str().unwrap_or("").to_string());
        }
        panel.state.loaded(1, content);
        panel.settle();
        Bench { panel, log }
    }

    fn key(&mut self, chunk: &str) {
        let parsed = ubume_term::input::parse_input(chunk);
        let rendered = self.panel.clone();
        let calls = Panel::key(
            &mut self.panel,
            &rendered,
            &parsed.input,
            &parsed.key,
            true,
            &mut true,
            0.0,
        );
        self.panel.settle();
        self.log.extend(
            calls
                .iter()
                .map(|call| call.as_str().unwrap_or("").to_string()),
        );
    }

    fn frame(&self) -> String {
        let ansi = ubume_layout::render_to_string(&self.panel.draw(true, "purple"), 96);
        let rows = ansi.split('\n').count() as u16;
        ubume_testkit::Grid::from_ansi(&ansi, 96, rows)
            .text()
            .join("\n")
    }
}

#[test]
fn shows_prompts_and_replies_with_tool_calls_collapsed_until_expanded() {
    let mut bench = Bench::mount(Ok(demo_content()));
    let frame = bench.frame();
    assert!(frame.contains("Claude Code · Fix flaky test"));
    assert!(frame.contains("/work/app"));
    assert!(frame.contains("▾ You"));
    assert!(frame.contains("List the files please"));
    assert!(frame.contains("▸ Bash · List files"));
    assert!(!frame.contains("secret-output.txt"));
    assert!(frame.contains("There is one file."));

    bench.key("j");
    bench.key("\r");
    let frame = bench.frame();
    assert!(frame.contains("▾ Bash · List files"));
    assert!(frame.contains("secret-output.txt"));

    bench.key("e");
    assert!(
        !bench.frame().contains("secret-output.txt"),
        "e collapses every tool when all are expanded"
    );
}

#[test]
fn searches_entries_and_routes_o_c_and_escape() {
    let mut bench = Bench::mount(Ok(demo_content()));
    bench.key("/");
    for ch in "one file".chars() {
        bench.key(&ch.to_string());
    }
    bench.key("\r");
    let frame = bench.frame();
    assert!(frame.contains("There is one file."));
    assert!(!frame.contains("List the files please"));
    bench.key("o");
    bench.key("c");
    bench.key("\u{1b}");
    assert_eq!(bench.log, vec!["load:1", "native", "continue", "back"]);
}

#[test]
fn shows_extraction_notices_and_load_failures() {
    let mut content = demo_content();
    content.notice = Some("Best-effort extraction.".into());
    assert!(
        Bench::mount(Ok(content))
            .frame()
            .contains("Best-effort extraction.")
    );
    assert!(
        Bench::mount(Err("file vanished".into()))
            .frame()
            .contains("Could not read this session: file vanished")
    );
}

#[test]
fn an_answer_after_unmount_is_dropped() {
    let mut bench = Bench::mount(Err("first".into()));
    bench.panel.state.unmount();
    bench.panel.state.loaded(1, Ok(demo_content()));
    assert!(bench.frame().contains("Could not read this session: first"));
}

#[test]
fn a_key_press_does_not_wrap_five_thousand_entries_again() {
    let entries: Vec<Value> = (0..5000)
        .map(|i| {
            json!({
                "id": format!("e{i}"),
                "kind": if i % 2 == 0 { "user" } else { "assistant" },
                "title": format!("Entry {i}"),
                "text": format!("line one of {i}\n{}", "word ".repeat(40)),
            })
        })
        .collect();
    let content = TranscriptContent {
        entries: serde_json::from_value(Value::Array(entries)).expect("entries"),
        notice: None,
    };
    let mut bench = Bench::mount(Ok(content));
    let _ = bench.frame();
    let wrapped = bench.panel.state.wrap_count();
    assert!(wrapped > 0);
    for chunk in [
        "j",
        "j",
        "k",
        "\u{1b}[B",
        "\u{1b}[A",
        "\u{1b}[6~",
        "\u{1b}[5~",
    ] {
        bench.key(chunk);
        let _ = bench.frame();
    }
    assert_eq!(
        bench.panel.state.wrap_count(),
        wrapped,
        "a key press only moves the selection"
    );
}
