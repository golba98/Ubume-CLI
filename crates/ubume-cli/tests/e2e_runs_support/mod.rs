//! The machinery of the runs differential: a fake Codex that a test steers with marker files,
//! two applications started in the same throwaway home one after the other, a terminal that
//! keeps its whole history with colours, and the comparison of screens, argument logs and the
//! files an application saved.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Cell, CellColor, IsolatedEnv, PtySession};

pub const FAKE_CODEX: &str = include_str!("fake_codex.mjs");
pub const FAKE_AGY: &str = include_str!("fake_agy.mjs");
pub const FAKE_VIBE: &str = include_str!("fake_vibe.mjs");

/// Which provider's tool the fake stands in for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Codex,
    Agy,
    Vibe,
}

impl Tool {
    pub fn file(self) -> &'static str {
        match self {
            Tool::Codex => "codex",
            Tool::Agy => "agy",
            Tool::Vibe => "vibe",
        }
    }
    pub fn variable(self) -> &'static str {
        match self {
            Tool::Codex => "CODEX_EXECUTABLE",
            Tool::Agy => "AGY_EXECUTABLE",
            Tool::Vibe => "VIBE_EXECUTABLE",
        }
    }
    pub fn script(self) -> &'static str {
        match self {
            Tool::Codex => FAKE_CODEX,
            Tool::Agy => FAKE_AGY,
            Tool::Vibe => FAKE_VIBE,
        }
    }
    pub fn route(self) -> &'static str {
        match self {
            Tool::Codex => DEFAULT_ROUTE,
            Tool::Agy => AGY_ROUTE,
            Tool::Vibe => VIBE_ROUTE,
        }
    }
}

pub const VIBE_ROUTE: &str = r#"{"activeRoute":{"providerId":"mistral","modelId":"Vibe default","backendKind":"mistral-vibe-cli-auth"}}"#;

pub const AGY_ROUTE: &str = r#"{"activeRoute":{"providerId":"google","modelId":"gemini-fixture","backendKind":"antigravity-cli-auth"}}"#;

/// One step of a scenario.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// Bytes written at once, as one read of the keyboard.
    Send(&'static str),
    /// A prompt or command: the text, a pause, and Enter in a write of its own.
    Say(&'static str),
    /// Waits until the fake provider has reached the named hold (`wait` in its script).
    At(&'static str),
    /// Lets the fake provider go on from the named hold.
    Release(&'static str),
    /// Waits until the text is on the screen (viewport or history).
    See(&'static str),
    /// Waits until the text is no longer in the viewport.
    Gone(&'static str),
    /// Waits until the fake provider has been started this many times.
    Calls(u32),
    /// Lets this much time pass, for steps about time itself.
    Pause(u64),
    /// Resizes the terminal.
    Resize(u16, u16),
    /// Types `/exit` and waits for the program to leave.
    Exit,
    /// Presses Ctrl+C twice-free: a single Ctrl+C.
    CtrlC,
    /// Compares the two screens, and the logs of the fake provider so far.
    Compare(&'static str),
}

/// What a scenario starts both programs with.
pub struct Scenario {
    pub name: &'static str,
    /// The invocations of the fake Codex, as the JSON array its `plan.json` holds.
    pub plan: String,
    /// Files created under the project folder, as `(path, text)`.
    pub files: &'static [(&'static str, &'static str)],
    /// Files created under the sandbox root, as `(path, text)`.
    pub outside: &'static [(&'static str, &'static str)],
    pub args: &'static [&'static str],
    /// The workspace's provider file; the default route is Codex with the reasoning of the
    /// reference's tests.
    pub providers: Option<&'static str>,
    /// Set to leave the fake executable missing.
    pub missing_executable: bool,
    pub steps: Vec<Step>,
    /// The tool the fake stands in for.
    pub tool: Tool,
    /// Compare what each application saved at the end.
    pub compare_saved: bool,
    /// Steps typed into a second start of each application with `--resume` of the chat the
    /// first start saved, over the same files.
    pub resume: Option<Vec<Step>>,
    /// Window sizes the scenario runs at, one after the other.
    pub sizes: Vec<(u16, u16)>,
}

impl Scenario {
    pub fn new(name: &'static str, plan: String, steps: Vec<Step>) -> Self {
        Scenario {
            name,
            plan,
            files: &[],
            outside: &[],
            args: &[],
            providers: None,
            missing_executable: false,
            steps,
            tool: Tool::Codex,
            compare_saved: true,
            resume: None,
            sizes: vec![(100, 30)],
        }
    }
}

pub const DEFAULT_ROUTE: &str = r#"{"activeRoute":{"providerId":"openai","modelId":"gpt-5.4","backendKind":"codex-cli-auth","reasoning":"high"}}"#;

pub fn host_of(env: &IsolatedEnv) -> Host {
    let pairs = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()));
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &env.home().display().to_string(),
        &env.project().display().to_string(),
    )
}

fn make_executable(path: &Path) {
    ubume_testkit::make_executable(path);
}

/// The fake provider's folder.
pub fn fake_dir(env: &IsolatedEnv) -> PathBuf {
    env.root().join("fake")
}

/// Puts the sandbox in the state a scenario starts from: nothing saved by an earlier run, the
/// scenario's files, the fake provider with its plan, and a saved route that selects it.
pub fn prepare(env: &IsolatedEnv, scenario: &Scenario) {
    for folder in ["data", "plans", "codex", "claude", "gemini", "vibe", "fake"] {
        let _ = std::fs::remove_dir_all(env.root().join(folder));
    }
    for folder in ["data", "plans", "fake"] {
        std::fs::create_dir_all(env.root().join(folder)).expect("folder");
    }
    let _ = std::fs::remove_dir_all(env.project());
    std::fs::create_dir_all(env.project()).expect("project");
    std::fs::write(
        env.home().join(".ubume-settings.json"),
        r#"{"updateCheck":{"enabled":false}}"#,
    )
    .expect("settings");
    let write = |base: &Path, path: &str, text: &str| {
        let file = base.join(path);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("folders");
        std::fs::write(file, text).expect("a file");
    };
    for (path, text) in scenario.files {
        write(&env.project(), path, text);
    }
    for (path, text) in scenario.outside {
        write(env.root(), path, text);
    }
    let fake = fake_dir(env);
    std::fs::write(fake.join("plan.json"), &scenario.plan).expect("plan");
    std::fs::write(fake.join(scenario.tool.file()), scenario.tool.script()).expect("fake tool");
    make_executable(&fake.join(scenario.tool.file()));
    let host = host_of(env);
    let workspace = resolve_workspace_root(&host);
    let file = get_provider_workspace_config_file(&host, &workspace, false);
    std::fs::create_dir_all(Path::new(&file).parent().expect("a parent")).expect("folders");
    std::fs::write(file, scenario.providers.unwrap_or(scenario.tool.route())).expect("providers");
}

/// A terminal that keeps everything the program drew, with colours.
pub struct Term {
    pub session: PtySession,
    parser: vt100::Parser,
    /// A frame whose end has not arrived.
    unshown: Vec<u8>,
}

/// What a program writes around a frame, so that a terminal shows it whole.
const FRAME_BEGIN: &[u8] = b"\x1b[?2026h";
const FRAME_END: &[u8] = b"\x1b[?2026l";

/// How much of `output` a terminal shows: all but a frame that has no end yet, and all but the
/// first bytes of what may become a mark.
fn shown(output: &[u8]) -> usize {
    let last = |mark: &[u8]| output.windows(mark.len()).rposition(|bytes| bytes == mark);
    match (last(FRAME_BEGIN), last(FRAME_END)) {
        (Some(begin), end) if end.is_none_or(|end| end < begin) => begin,
        _ => {
            let cut = (1..FRAME_BEGIN.len())
                .rev()
                .find(|length| output.ends_with(&FRAME_BEGIN[..*length]));
            output.len() - cut.unwrap_or(0)
        }
    }
}

fn dimension(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value.max(1)).expect("positive")
}

fn cell_of(cell: &vt100::Cell) -> Cell {
    let text = if cell.has_contents() {
        cell.contents().to_string()
    } else if cell.is_wide_continuation() {
        String::new()
    } else {
        " ".to_string()
    };
    Cell {
        text,
        fg: CellColor::from(cell.fgcolor()),
        bg: CellColor::from(cell.bgcolor()),
        bold: cell.bold(),
        dim: cell.dim(),
        italic: cell.italic(),
        underline: cell.underline(),
        inverse: cell.inverse(),
    }
}

/// Everything on a terminal: the history that scrolled off, then the visible rows.
#[derive(Clone)]
pub struct Whole {
    pub columns: u16,
    pub history: usize,
    pub rows: Vec<Vec<Cell>>,
}

impl Whole {
    pub fn text(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }
}

impl Term {
    pub fn new(session: PtySession, columns: u16, rows: u16) -> Term {
        Term {
            session,
            parser: vt100::Parser::new(dimension(rows), dimension(columns), 100_000),
            unshown: Vec::new(),
        }
    }

    /// Takes in what the program has drawn so far.
    pub fn pump(&mut self) {
        self.unshown.extend(self.session.take_output());
        let length = shown(&self.unshown);
        let bytes: Vec<u8> = self.unshown.drain(..length).collect();
        self.parser.process(&bytes);
    }

    /// Reads output for `ms` milliseconds whether or not it goes quiet (a spinner never does).
    pub fn run_for(&mut self, ms: u64) {
        let start = Instant::now();
        let length = Duration::from_millis(ms);
        self.session
            .wait_for("a pause", length + Duration::from_millis(50), |_| {
                start.elapsed() >= length
            });
        self.pump();
    }

    /// The text of the screen without its animated parts.
    fn settled_text(&mut self) -> Vec<String> {
        let mut whole = self.whole();
        normalise_animation(&mut whole);
        whole.text()
    }

    /// Reads until the text of the screen (history included) has stayed the same for a while:
    /// colours may still shimmer, which is not a change.
    pub fn rest(&mut self) {
        let start = Instant::now();
        let mut same = 0;
        let mut last = self.settled_text();
        while same < 5 {
            self.run_for(250);
            let now = self.settled_text();
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the screen never came to rest; it changed from\n{}\nto\n{}",
                last.join("\n"),
                now.join("\n")
            );
            if now == last {
                same += 1;
            } else {
                same = 0;
                last = now;
            }
        }
    }

    /// Waits for `done` on the visible and scrolled-off text, for at most `seconds`.
    pub fn wait_text(&mut self, what: &str, seconds: u64, done: impl Fn(&[String]) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            let rows = self.whole().text();
            if done(&rows) {
                return;
            }
            if start.elapsed() > Duration::from_secs(seconds) {
                panic!("timed out waiting for {what}; screen:\n{}", rows.join("\n"));
            }
            self.session.wait_for("output", Duration::from_secs(1), {
                let began = Instant::now();
                move |_| began.elapsed() > Duration::from_millis(30)
            });
        }
    }

    /// Types a line, and presses Enter once the program shows it. A program that reads both in
    /// one piece, because the computer was busy, takes them for pasted text and stays there.
    pub fn enter(&mut self, text: &str) {
        self.session.send(text.as_bytes());
        self.run_for(300);
        let start = text.split_whitespace().next().unwrap_or("").to_string();
        self.wait_text(text, 30, |rows| {
            rows.iter()
                .any(|row| row.contains('❯') && row.contains(&start))
        });
        self.session.send(b"\r");
    }

    pub fn viewport_text(&mut self) -> Vec<String> {
        self.pump();
        let screen = self.parser.screen();
        let (_, columns) = screen.size();
        screen
            .rows(0, columns.get())
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.pump();
        self.session.resize(columns, rows);
        self.parser
            .screen_mut()
            .set_size(dimension(rows), dimension(columns));
    }

    pub fn whole(&mut self) -> Whole {
        self.pump();
        self.parser.screen_mut().set_scrollback(usize::MAX);
        let history = self.parser.screen().scrollback();
        let (rows_count, columns) = self.parser.screen().size();
        let mut rows = Vec::new();
        for offset in (1..=history).rev() {
            self.parser.screen_mut().set_scrollback(offset);
            let screen = self.parser.screen();
            rows.push(
                (0..columns.get())
                    .map(|c| cell_of(screen.cell(0, c).expect("a cell")))
                    .collect(),
            );
        }
        self.parser.screen_mut().set_scrollback(0);
        let screen = self.parser.screen();
        for r in 0..rows_count.get() {
            rows.push(
                (0..columns.get())
                    .map(|c| cell_of(screen.cell(r, c).expect("a cell")))
                    .collect(),
            );
        }
        Whole {
            columns: columns.get(),
            history,
            rows,
        }
    }
}

/// Starts one of the two applications in `env`.
pub fn start(
    of_reference: bool,
    oracle: &Path,
    env: &IsolatedEnv,
    scenario: &Scenario,
    args: &[&str],
    size: (u16, u16),
) -> Term {
    let mut vars: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let mut set = |name: &str, value: &str| {
        vars.retain(|(have, _)| have != name);
        vars.push((name.to_string(), value.to_string()));
    };
    if !scenario.missing_executable {
        set(
            scenario.tool.variable(),
            &fake_dir(env)
                .join(scenario.tool.file())
                .display()
                .to_string(),
        );
    }
    set("UBUME_FAKE_DIR", &fake_dir(env).display().to_string());
    set("UBUME_USAGE_COOLDOWN_SECONDS", "0");
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    let session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        let mut argv = vec![launcher.as_str()];
        argv.extend_from_slice(args);
        PtySession::spawn_in(&node, &argv, &pairs, Some(&env.project()), size.0, size.1)
    } else {
        PtySession::spawn_in(
            Path::new(env!("CARGO_BIN_EXE_ubume")),
            args,
            &pairs,
            Some(&env.project()),
            size.0,
            size.1,
        )
    };
    let mut term = Term::new(session, size.0, size.1);
    term.wait_text("the start-up screen", 30, |rows| {
        rows.iter().any(|row| row.contains("v0.1.18"))
    });
    // A prompt sent before the login check has ended is answered with a warning.
    if scenario.tool == Tool::Codex && !scenario.missing_executable {
        wait_for_login_check(&mut term, env);
    }
    // The header animates for a moment; wait for it to come to rest.
    term.session.settle(Duration::from_millis(1500));
    term.pump();
    term
}

/// Both applications ask `login status --json` and then, as the fake tool answers neither,
/// `login status`.
fn wait_for_login_check(term: &mut Term, env: &IsolatedEnv) {
    let calls = fake_dir(env).join("calls.jsonl");
    let start = Instant::now();
    while !std::fs::read_to_string(&calls)
        .is_ok_and(|text| text.contains(r#"{"probe":["login","status"]}"#))
    {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the application did not check the login; screen:\n{}",
            term.whole().text().join("\n")
        );
        term.run_for(30);
    }
}

fn calls_made(env: &IsolatedEnv) -> u32 {
    std::fs::read_to_string(fake_dir(env).join("count"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn wait_file(term: &mut Term, path: &Path, what: &str) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out waiting for {what}; screen:\n{}",
            term.whole().text().join("\n")
        );
        term.run_for(30);
    }
}

/// Types the steps into one program and returns what it showed at each comparison.
pub fn record(
    term: &mut Term,
    env: &IsolatedEnv,
    steps: &[Step],
) -> Vec<(&'static str, Whole, Vec<String>)> {
    let mut shown = Vec::new();
    for step in steps {
        match *step {
            Step::Send(text) => {
                term.session.send(text.as_bytes());
                term.run_for(300);
            }
            Step::Say(text) => {
                term.enter(text);
                term.run_for(300);
            }
            Step::At(name) => {
                wait_file(term, &fake_dir(env).join(format!("at-{name}")), name);
                term.rest();
            }
            Step::Release(name) => {
                std::fs::write(fake_dir(env).join(format!("go-{name}")), "").expect("release");
                term.run_for(300);
            }
            Step::See(text) => {
                term.wait_text(text, 30, |rows| rows.iter().any(|row| row.contains(text)));
                term.rest();
            }
            Step::Gone(text) => {
                term.wait_text(text, 30, |rows| !rows.iter().any(|row| row.contains(text)));
                term.rest();
            }
            Step::Calls(count) => {
                let start = Instant::now();
                while calls_made(env) < count {
                    assert!(
                        start.elapsed() < Duration::from_secs(30),
                        "the fake provider was not started {count} times"
                    );
                    term.run_for(30);
                }
            }
            Step::Pause(ms) => term.run_for(ms),
            Step::CtrlC => {
                term.session.send(b"\x03");
                term.run_for(500);
            }
            Step::Exit => {
                term.enter("/exit");
                let code = term.session.wait_exit(Duration::from_secs(20));
                assert_eq!(code, 0, "the program leaves cleanly");
                term.pump();
            }
            Step::Resize(columns, rows) => {
                term.resize(columns, rows);
                term.run_for(800);
            }
            Step::Compare(what) => {
                term.rest();
                let calls = normalise_calls(env);
                let mut whole = term.whole();
                normalise_animation(&mut whole);
                shown.push((what, whole, calls));
            }
        }
    }
    shown
}

/// The fake provider's log, with the sandbox's own folder written as `<root>` and the volatile
/// parts of the prompt text it was given removed.
pub fn normalise_calls(env: &IsolatedEnv) -> Vec<String> {
    let root = env.root().display().to_string();
    let text = std::fs::read_to_string(fake_dir(env).join("calls.jsonl")).unwrap_or_default();
    // Probes (login status, the model inventory) run side by side; their order is not part of
    // the behaviour, so they come first, sorted, then the runs in the order they started.
    let (mut probes, runs): (Vec<String>, Vec<String>) = text
        .lines()
        .map(|line| line.replace(&root, "<root>"))
        .partition(|line| line.starts_with(r#"{"probe""#));
    probes.sort();
    probes.extend(runs);
    probes
}

/// The files saved under the sandbox's data folders, as `(path, text)` with the sandbox folder
/// written as `<root>`; the volatile values are masked by `mask`.
pub fn saved_files(env: &IsolatedEnv) -> Vec<(String, String)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let relative = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                out.push((relative, text));
            }
        }
    }
    let mut files = Vec::new();
    for folder in ["data", "plans"] {
        walk(&env.root().join(folder), env.root(), &mut files);
    }
    let root = env.root().display().to_string();
    let mut files: Vec<(String, String)> = files
        .into_iter()
        .map(|(path, text)| {
            let text = text.replace(&root, "<root>");
            let masked = mask(&path, &text);
            (mask_path(&path.replace(&root, "<root>")), masked)
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// Cells that look different between two screens, as lines.
pub fn differences(got: &Whole, want: &Whole, limit: usize) -> Vec<String> {
    let mut found = Vec::new();
    if got.columns != want.columns || got.rows.len() != want.rows.len() {
        found.push(format!(
            "size: got {} columns and {} rows ({} of history), want {} columns and {} rows ({} of history)",
            got.columns,
            got.rows.len(),
            got.history,
            want.columns,
            want.rows.len(),
            want.history
        ));
    }
    let rows = got.rows.len().min(want.rows.len());
    // Compare from the bottom: when the histories differ in length the end of both is what
    // the user is looking at.
    let (got_text, want_text) = (got.text(), want.text());
    for index in 0..rows {
        let g = got.rows.len() - 1 - index;
        let w = want.rows.len() - 1 - index;
        for (column, (a, b)) in got.rows[g].iter().zip(&want.rows[w]).enumerate() {
            if !a.looks_like(b) {
                if found.len() >= limit {
                    found.push("…".to_string());
                    return found;
                }
                found.push(format!(
                    "row -{index} (got {g}: {:?} / want {w}: {:?}), column {column}: got {a:?} want {b:?}",
                    got_text[g], want_text[w]
                ));
                break;
            }
        }
    }
    found
}

fn mask_path(path: &str) -> String {
    mask(path, path)
}

/// Masks what differs on every run in a saved file: ids, times, durations, process details.
pub fn mask(path: &str, text: &str) -> String {
    use regex::Regex;
    let text = if path.ends_with("snapshot.json") {
        sort_tool_activity_keys(text)
    } else {
        text.to_string()
    };
    let rules: [(&str, &str); 10] = [
        (r"\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-\d+Z", "<time>"),
        (r"-[0-9a-f]{8}\.md", "-<rand>.md"),
        (r#""revision": "[\d:]+""#, r#""revision": "<revision>""#),
        (
            r"chat_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "chat_<id>",
        ),
        (r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z", "<time>"),
        (r"\b1[0-9]{12}\b", "<ms>"),
        (r#""durationMs": \d+"#, r#""durationMs": <n>"#),
        (r#""pid":\d+"#, r#""pid":<n>"#),
        (r#""(host|token)":"[^"]*""#, r#""$1":"<x>""#),
        (
            r#"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"#,
            "<uuid>",
        ),
    ];
    let mut text = text;
    for (pattern, with) in rules {
        let re = Regex::new(pattern).expect("a pattern");
        text = re.replace_all(&text, with).into_owned();
    }
    text
}

/// Panics with the first lines that differ between what the two applications saved.
#[track_caller]
pub fn assert_same_saved(got: &[(String, String)], want: &[(String, String)], what: &str) {
    let paths = |files: &[(String, String)]| files.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
    let (have, wanted) = (paths(got), paths(want));
    let only_got: Vec<_> = have.iter().filter(|p| !wanted.contains(p)).collect();
    let only_want: Vec<_> = wanted.iter().filter(|p| !have.contains(p)).collect();
    assert!(
        only_got.is_empty() && only_want.is_empty(),
        "{what}: the saved files differ\nonly in this application: {only_got:#?}\nonly in the reference: {only_want:#?}"
    );
    assert_eq!(
        have, wanted,
        "{what}: the saved files come in another order"
    );
    for ((path, got), (_, want)) in got.iter().zip(want) {
        if got == want {
            continue;
        }
        let differing: Vec<String> = got
            .lines()
            .zip(want.lines())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(8)
            .map(|(n, (a, b))| format!("line {}: got {a:?} want {b:?}", n + 1))
            .collect();
        panic!(
            "{what}: {path} differs ({} lines got, {} want)\n{}",
            got.lines().count(),
            want.lines().count(),
            differing.join("\n")
        );
    }
}

// ─── Building the fake provider's script ──────────────────────────────────────────────────

/// A JSON string literal.
pub fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A line of the event stream: `body` is the JSON object text.
pub fn out(body: &str) -> String {
    format!(r#"{{"out":{body}}}"#)
}

/// A line of raw standard output.
pub fn raw(text: &str) -> String {
    format!(r#"{{"out":{}}}"#, quoted(text))
}

/// A line of standard error.
pub fn err(text: &str) -> String {
    format!(r#"{{"err":{}}}"#, quoted(text))
}

/// Holds the fake provider until the test releases `name`.
pub fn hold(name: &str) -> String {
    format!(r#"{{"wait":{}}}"#, quoted(name))
}

pub fn exit(code: i32) -> String {
    format!(r#"{{"exit":{code}}}"#)
}

pub fn hang() -> String {
    r#"{"hang":true}"#.to_string()
}

/// Writes a file in the working folder.
pub fn write_file(path: &str, text: &str) -> String {
    format!(r#"{{"write":[{},{}]}}"#, quoted(path), quoted(text))
}

pub fn thread_started() -> String {
    out(r#"{"type":"thread.started","thread_id":"thread-1"}"#)
}

pub fn turn_started() -> String {
    out(r#"{"type":"turn.started"}"#)
}

pub fn turn_completed() -> String {
    out(
        r#"{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":20}}"#,
    )
}

/// An `agent_message` item at a phase (`item.started`, `item.updated`, `item.completed`) with
/// the whole text so far.
pub fn message(phase: &str, id: &str, text: &str) -> String {
    out(&format!(
        r#"{{"type":"{phase}","item":{{"id":"{id}","type":"agent_message","text":{}}}}}"#,
        quoted(text)
    ))
}

pub fn reasoning(phase: &str, id: &str, text: &str) -> String {
    out(&format!(
        r#"{{"type":"{phase}","item":{{"id":"{id}","type":"reasoning","text":{}}}}}"#,
        quoted(text)
    ))
}

pub fn command(
    phase: &str,
    id: &str,
    command: &str,
    status: &str,
    output: &str,
    code: i32,
) -> String {
    let extra = if status == "in_progress" {
        String::new()
    } else {
        format!(
            r#","aggregated_output":{},"exit_code":{code}"#,
            quoted(output)
        )
    };
    out(&format!(
        r#"{{"type":"{phase}","item":{{"id":"{id}","type":"command_execution","command":{},"status":"{status}"{extra}}}}}"#,
        quoted(command)
    ))
}

pub fn file_change(id: &str, path: &str, kind: &str) -> String {
    out(&format!(
        r#"{{"type":"item.completed","item":{{"id":"{id}","type":"file_change","changes":[{{"path":{},"kind":"{kind}"}}],"status":"completed"}}}}"#,
        quoted(path)
    ))
}

/// The script of the fake provider: one list of steps per invocation.
pub fn plan(invocations: &[Vec<String>]) -> String {
    let runs: Vec<String> = invocations
        .iter()
        .map(|steps| format!("[{}]", steps.join(",\n ")))
        .collect();
    format!("[{}]", runs.join(",\n"))
}

/// A run that streams `text` in pieces held at the given points and ends cleanly after a hold
/// named `end`, so that the end of the stream is seen before the process leaves.
pub fn answer(pieces: &[(&str, Option<&str>)]) -> Vec<String> {
    let mut steps = vec![thread_started(), turn_started()];
    let mut text = String::new();
    for (index, (piece, hold_name)) in pieces.iter().enumerate() {
        text.push_str(piece);
        let phase = if index == 0 {
            "item.started"
        } else {
            "item.updated"
        };
        steps.push(message(phase, "m1", &text));
        if let Some(name) = hold_name {
            steps.push(hold(name));
        }
    }
    steps.push(message("item.completed", "m1", &text));
    steps.push(turn_completed());
    steps.push(hold("end"));
    steps
}

// ─── Animation ────────────────────────────────────────────────────────────────────────────

/// Makes the animated parts of a screen equal, each narrowly and by name:
/// - `spinner_frame`: the braille frame before the working label becomes one fixed frame.
/// - `shell_duration`: "• 0.02s" at the end of an "Executed shell" notice becomes "• 0s".
/// - `working_label`: the "✧ Codex is working" label of the composer's status line shimmers
///   through colours; its cells keep their text but lose their colour and weight.
/// - `tool_cursor`: a running tool's line ends in a blinking `▌`; it becomes a space.
/// - `tool_duration`: the time a finished tool took (`2.0s`, `1ms`) becomes `0`.
/// - `start_timer`: the elapsed seconds after "Starting Codex" count up; digits become `0`.
pub fn normalise_animation(whole: &mut Whole) {
    let texts = whole.text();
    for (row, text) in whole.rows.iter_mut().zip(texts) {
        // `spinner_frame`: the braille spinner before the status line.
        let is_status = text.contains('✧');
        let spins = text
            .chars()
            .nth(1)
            .is_some_and(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
            && text.chars().nth(2) == Some(' ');
        let mut text = text;
        let braille = |c: char| ('\u{2800}'..='\u{28ff}').contains(&c);
        let frame = row
            .iter_mut()
            .take(4)
            .find(|cell| !cell.text.is_empty() && cell.text.chars().all(braille));
        if let (true, Some(cell)) = (is_status || spins, frame) {
            cell.text = "⠋".to_string();
            text = text
                .chars()
                .map(|c| if braille(c) { '⠋' } else { c })
                .collect();
        }
        if is_status && (text.starts_with(" ✧ ") || text.starts_with(" ⠋ ✧ ")) {
            // The label runs to the first gap of three spaces (the hint follows it).
            let label_end = text.find("   ").unwrap_or(text.len());
            let label_chars = text[..label_end].chars().count();
            for cell in row.iter_mut().take(label_chars) {
                cell.fg = CellColor::Default;
                cell.bold = false;
                cell.dim = false;
                cell.italic = false;
            }
        }
        for cell in row.iter_mut() {
            if cell.text == "▌" && text.trim_start().starts_with("• ") {
                cell.text = " ".to_string();
            }
        }
        if text.contains("Executed shell:") || text.contains("Shell command failed") {
            let chars: Vec<char> = text.chars().collect();
            if let Some(bullet) = text.rfind("• ") {
                let from = text[..bullet].chars().count() + 2;
                let token: String = chars[from..].iter().collect();
                if token.ends_with('s')
                    && token[..token.len() - 1]
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == '.')
                {
                    for (index, cell) in row
                        .iter_mut()
                        .enumerate()
                        .skip(from)
                        .take(chars.len() - from)
                    {
                        cell.text = if index == from { "0" } else { "s" }.to_string();
                    }
                }
            }
        }
        // `tool_duration`: how long a finished tool took, at the end of its line.
        let trimmed = text.trim_start();
        if trimmed.starts_with("✓ ") || trimmed.starts_with("✕ ") {
            let chars: Vec<char> = text.chars().collect();
            let end = chars.len();
            let mut start = end;
            while start > 0 && !chars[start - 1].is_whitespace() {
                start -= 1;
            }
            let token: String = chars[start..end].iter().collect();
            let digits = token.trim_end_matches("ms").trim_end_matches('s');
            if start < end
                && token != digits
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
            {
                for (index, cell) in row.iter_mut().enumerate().take(end).skip(start) {
                    cell.text = if index == start { "0" } else { " " }.to_string();
                }
            }
        }
        let starting = text.trim_start().starts_with("Starting ")
            || text.trim_start().starts_with("Still waiting for ")
            || text.contains(" is still starting.");
        if starting {
            for cell in row.iter_mut() {
                if cell.text.chars().all(|c| c.is_ascii_digit()) && !cell.text.is_empty() {
                    cell.text = "0".to_string();
                }
            }
        }
    }
}

/// The id of the one chat saved in the sandbox.
pub fn saved_chat_id(env: &IsolatedEnv) -> String {
    fn find(dir: &Path, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("chat_") && entry.path().is_dir() {
                found.push(name);
            } else if entry.path().is_dir() {
                find(&entry.path(), found);
            }
        }
    }
    let mut found = Vec::new();
    find(&env.root().join("data/chats"), &mut found);
    assert_eq!(found.len(), 1, "one chat was saved: {found:?}");
    found.remove(0)
}

/// `tool_activity_key_order`: the reference creates a tool activity with the keys of its first
/// sighting and appends later ones (`output` after `streamSeq` when a tool was seen running
/// first), so the order is history, not data. Tool activities are saved with sorted keys, so
/// both applications' files compare on content.
fn sort_tool_activity_keys(text: &str) -> String {
    use ubume_json::Value;
    fn walk(value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let Some(Value::Array(items)) = map.get_mut("toolActivities") {
                    for item in items.iter_mut() {
                        if let Value::Object(tool) = item {
                            let mut pairs: Vec<(String, Value)> =
                                std::mem::take(tool).into_iter().collect();
                            pairs.sort_by(|a, b| a.0.cmp(&b.0));
                            tool.extend(pairs);
                        }
                    }
                }
                for child in map.values_mut() {
                    walk(child);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    match ubume_json::parse(text) {
        Ok(mut value) => {
            walk(&mut value);
            ubume_json::stringify_pretty(&value)
        }
        Err(_) => text.to_string(),
    }
}

// ─── Antigravity's stream ─────────────────────────────────────────────────────────────────

/// A piece of the answer.
pub fn agy_delta(text: &str) -> String {
    out(&format!(
        r#"{{"event":"step_update","step_update":{{"conversation_id":"conv-1","step_index":1,"step_type":"agent_response","text_delta":{}}}}}"#,
        quoted(text)
    ))
}

/// A tool step, running or done.
pub fn agy_tool(index: u32, command: &str, done: bool, output: &str) -> String {
    let state = if done { "DONE" } else { "RUNNING" };
    let info = if done {
        format!(
            r#"{{"parameters":{{"CommandLine":{}}},"output":{}}}"#,
            quoted(command),
            quoted(output)
        )
    } else {
        format!(r#"{{"parameters":{{"CommandLine":{}}}}}"#, quoted(command))
    };
    out(&format!(
        r#"{{"event":"step_update","step_update":{{"conversation_id":"conv-1","step_index":{index},"step_type":"tool","state":"{state}","tool_name":"run_command","duration_seconds":1,"tool_info":{info}}}}}"#
    ))
}

/// The final result.
pub fn agy_result(response: &str) -> String {
    out(&format!(
        r#"{{"event":"result","result":{{"status":"SUCCESS","conversation_id":"conv-1","response":{},"usage":{{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}}}}"#,
        quoted(response)
    ))
}

// ─── Vibe's stream ────────────────────────────────────────────────────────────────────────

/// One assistant message of `vibe -p --output streaming`.
pub fn vibe_message(text: &str) -> String {
    out(&format!(
        r#"{{"role":"assistant","content":{}}}"#,
        quoted(text)
    ))
}
