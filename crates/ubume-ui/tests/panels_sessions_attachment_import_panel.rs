//! Replays the import confirmation goldens dumped by
//! `parity/ui/panels_sessions_attachment_import_panel.ts` (every frame the reference's Ink
//! drew, cell for cell, and the callbacks after every key), and ports the cases of the
//! colocated reference test (`AttachmentImportPanel.test.tsx`).
//!
//! Every replayed case is also recorded without its frames, in
//! `snapshots/ui/attachment_import_panel/`: what each key asks for and which button is
//! highlighted. The recording is then typed again from what it holds alone.

mod panel_support;
mod panels_sessions_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::path::Flavor;
use ubume_layout::render_to_string;
use ubume_term::input::{Key, parse_input};
use ubume_testkit::{Grid, KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::attachment_import_panel::{
    AttachmentImportAction, AttachmentImportProps, AttachmentImportState, PendingImportFile,
    compact_home_path, view,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileJson {
    src_path: String,
    raw_path: String,
    dest_filename: String,
    is_image: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    dir: usize,
    vision: Option<bool>,
    files_list: Vec<FileJson>,
}

#[derive(Deserialize)]
struct Compact {
    value: String,
    home: String,
    got: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    compact: Vec<Compact>,
    cases: Vec<Case>,
}

const DIRS: [&str; 10] = [
    "/work/app/.ubume/attachments",
    "/work/app/att",
    "/work/app",
    "/home/parity/.ubume/attachments",
    "/home/parity",
    "/home/parity2/attachments",
    "/var/data/attachments",
    "/work/app/../other/att",
    "/",
    "/home/parity/日本語/添付 😀",
];

/// The panel and what it is drawn from.
#[derive(Clone)]
struct Panel {
    state: AttachmentImportState,
    files: Vec<PendingImportFile>,
    dir: String,
    workspace: String,
    home: String,
    cwd: String,
    flavor: Flavor,
    vision: Option<bool>,
}

impl Panel {
    fn props(&self, focused: bool) -> AttachmentImportProps<'_> {
        AttachmentImportProps {
            files: &self.files,
            attachments_dir: &self.dir,
            workspace_root: &self.workspace,
            home_dir: &self.home,
            cwd: &self.cwd,
            flavor: self.flavor,
            model_supports_vision: self.vision,
            focused,
        }
    }

    fn draw(&self, name: &str) -> ubume_layout::Element {
        view(&self.props(true), &self.state, theme(name))
    }

    fn text(&self, columns: usize) -> String {
        let ansi = render_to_string(&self.draw("purple"), columns);
        let rows = ansi.split('\n').count() as u16;
        Grid::from_ansi(&ansi, columns as u16, rows)
            .text()
            .join("\n")
    }
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        _input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        self.state
            .input(&rendered.state, key, &props)
            .into_iter()
            .map(|action| match action {
                AttachmentImportAction::Confirm => json!("confirm"),
                AttachmentImportAction::Cancel => json!("cancel"),
            })
            .collect()
    }
}

/// Everything a person could see change.
fn state(panel: &Panel) -> Value {
    let button = ["import", "cancel"][panel.state.selected()];
    json!({ "selected": button })
}

/// Types a recording again. No key depends on the files, the folders or the size.
fn rerun(case: &KeyCase) -> KeyCase {
    let mut panel = windows_panel(vec![test_file()], None);
    let mut ink = InkInput::new();
    case.rerun((Vec::new(), state(&panel)), |step| {
        let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
        (calls, state(&panel))
    })
}

fn replay(file: &str, part: &str) {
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
        let panel = Panel {
            state: AttachmentImportState::new(),
            files: case
                .props
                .files_list
                .iter()
                .map(|file| PendingImportFile {
                    src_path: file.src_path.clone(),
                    raw_path: file.raw_path.clone(),
                    dest_filename: file.dest_filename.clone(),
                    is_image: file.is_image,
                })
                .collect(),
            dir: DIRS[case.props.dir].to_string(),
            workspace: "/work/app".to_string(),
            home: "/home/parity".to_string(),
            cwd: "/work/app".to_string(),
            flavor: Flavor::Posix,
            vision: case.props.vision,
        };
        let mut panel = panel;
        let mut ink = InkInput::new();
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(&case.theme),
            case.columns,
            &case.initial.frame,
        );
        let mut keys = KeyCase {
            case: what(""),
            props: json!({}),
            calls: case.initial.calls.clone(),
            state: state(&panel),
            steps: Vec::new(),
        };
        for (index, step) in case.frames.iter().enumerate() {
            let got = ink.step(&mut panel, step.write.as_deref(), step.wait);
            keys.steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: got.clone(),
                state: state(&panel),
            });
            report.check(
                || what(&format!("calls after step {index}")),
                got,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index}")),
                &panel.draw(&case.theme),
                case.columns,
                &step.frame,
            );
        }
        recorded.push(keys);
    }
    for item in &golden.compact {
        report.check(
            || format!("compact_home_path {:?} {:?}", item.value, item.home),
            compact_home_path(&item.value, &item.home),
            item.got.clone(),
        );
    }
    report.finish(file);
    let folder = format!("ui/attachment_import_panel/{part}");
    let mut snapshots = Snapshots::new(&folder);
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    rerun_keys(&folder, "keys", rerun);
}

#[test]
fn import_states_match_the_reference() {
    replay(
        "panels_sessions_attachment_import_panel_frames.json",
        "frames",
    );
}

#[test]
fn import_key_sequences_match_the_reference_a() {
    replay(
        "panels_sessions_attachment_import_panel_keys_a.json",
        "keys_a",
    );
}

#[test]
fn import_key_sequences_match_the_reference_b() {
    replay(
        "panels_sessions_attachment_import_panel_keys_b.json",
        "keys_b",
    );
}

// The reference test's file: Windows paths, so the win32 flavor.
fn windows_panel(files: Vec<PendingImportFile>, vision: Option<bool>) -> Panel {
    Panel {
        state: AttachmentImportState::new(),
        files,
        dir: "C:\\Users\\Example\\AppData\\Local\\Ubume\\workspaces\\example1\\attachments".into(),
        workspace: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal".into(),
        home: "C:\\Users\\Example".into(),
        cwd: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal".into(),
        flavor: Flavor::Win32,
        vision,
    }
}

fn test_file() -> PendingImportFile {
    let path = "C:\\Users\\Example\\OneDrive\\Screenshots\\Screenshot 2026-05-18.png".to_string();
    PendingImportFile {
        src_path: path.clone(),
        raw_path: path,
        dest_filename: "Screenshot 2026-05-18.png".into(),
        is_image: true,
    }
}

/// Feeds stdin chunks the way Ink does, returning what the panel asked for.
fn press(panel: &mut Panel, chunks: &[&str]) -> Vec<AttachmentImportAction> {
    let mut all = Vec::new();
    for chunk in chunks {
        let rendered = panel.clone();
        let parsed = parse_input(chunk);
        let props = rendered.props(true);
        all.extend(panel.state.input(&rendered.state, &parsed.key, &props));
    }
    all
}

#[test]
fn compact_home_path_abbreviates_attachment_paths_below_the_home_directory() {
    assert_eq!(
        compact_home_path(
            "/home/k9-vortex/.local/share/ubume/workspaces/example/attachments",
            "/home/k9-vortex"
        ),
        "~/.local/share/ubume/workspaces/example/attachments"
    );
}

#[test]
fn renders_filename_and_destination_path() {
    let panel = windows_panel(vec![test_file()], None);
    let text = panel.text(120);
    assert!(text.contains("Screenshot 2026-05-18.png"));
    assert!(
        text.contains("AppData/Local/Ubume/workspaces/example1/attachments"),
        "{text}"
    );
}

#[test]
fn enter_confirms() {
    let mut panel = windows_panel(vec![test_file()], None);
    assert_eq!(
        press(&mut panel, &["\r"]),
        vec![AttachmentImportAction::Confirm]
    );
}

#[test]
fn escape_cancels() {
    let mut panel = windows_panel(vec![test_file()], None);
    assert_eq!(
        press(&mut panel, &["\u{1b}"]),
        vec![AttachmentImportAction::Cancel]
    );
}

#[test]
fn both_import_actions_share_one_row() {
    let panel = windows_panel(vec![test_file()], None);
    assert!(
        panel
            .text(120)
            .lines()
            .any(|line| line.contains("› Import once · ") && line.contains("Cancel"))
    );
}

#[test]
fn right_then_enter_cancels() {
    let mut panel = windows_panel(vec![test_file()], None);
    assert_eq!(
        press(&mut panel, &["\u{1b}[C", "\r"]),
        vec![AttachmentImportAction::Cancel]
    );
}

#[test]
fn vertical_arrows_are_ignored() {
    let mut panel = windows_panel(vec![test_file()], None);
    assert_eq!(
        press(&mut panel, &["\u{1b}[B", "\r"]),
        vec![AttachmentImportAction::Confirm]
    );
}

#[test]
fn vision_warning_matrix() {
    let mut text_file = test_file();
    text_file.is_image = false;
    let warns = |files: Vec<PendingImportFile>, vision| {
        windows_panel(files, vision)
            .text(120)
            .contains("active model may not support images")
    };
    assert!(warns(vec![test_file()], Some(false)));
    assert!(!warns(vec![test_file()], None));
    assert!(!warns(vec![test_file()], Some(true)));
    assert!(!warns(vec![text_file], Some(false)));
}

#[test]
fn keys_without_focus_do_nothing() {
    let mut panel = windows_panel(vec![test_file()], None);
    let rendered = panel.clone();
    let key = parse_input("\r").key;
    let props = rendered.props(false);
    assert!(panel.state.input(&rendered.state, &key, &props).is_empty());
}

#[test]
fn the_enter_of_a_chunk_acts_on_the_button_drawn() {
    let mut panel = windows_panel(vec![test_file()], None);
    let rendered = panel.clone();
    let props = rendered.props(true);
    let mut actions = Vec::new();
    for event in ["\u{1b}[C", "\r"] {
        let parsed = parse_input(event);
        actions.extend(panel.state.input(&rendered.state, &parsed.key, &props));
    }
    assert_eq!(actions, vec![AttachmentImportAction::Confirm]);
    assert_eq!(panel.state.selected(), 1);
}
