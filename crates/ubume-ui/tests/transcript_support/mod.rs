//! Shared replay support for the transcript goldens: the stand-in for the application loop
//! around [`TranscriptState`] (render, then run its timed work until it settles), and the
//! comparison of what it wrote with the frames the reference's Ink wrote.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use std::time::Duration;

use serde_json::Value;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_layout::{Element, TextNode};
use ubume_term::Line;
use ubume_term::color::{ColorDepth, encode_line};
use ubume_testkit::{Grid, Report};
use ubume_ui::layout::create_terminal_viewport;
use ubume_ui::theme::Theme;
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::transcript_shell::{
    TranscriptFrame, TranscriptShellProps, TranscriptState,
};

/// A host like the one the parity scripts run under: Linux, a home that is not the workspace.
pub fn host() -> Host {
    Host::new(
        Platform::Linux,
        Env::from_pairs(Platform::Linux, std::iter::empty::<(&str, &str)>()),
        "/home/tester",
        "/work/space",
    )
}

/// One step's props as a golden stores them, decoded.
pub struct Owned {
    pub cols: usize,
    pub rows: usize,
    pub composer: Option<Element>,
    pub composer_rows: usize,
    pub notice: Option<String>,
    pub logo_style: StartupLogoStyle,
    pub middle_line: StartupHeaderMiddleLine,
    pub usage_label: Option<String>,
    pub model_label: Option<String>,
    pub summary: Option<RuntimeSummary>,
    pub theme: String,
    pub startup_animation: bool,
    pub visible: bool,
    pub clear_count: u64,
    pub repaint_generation: u64,
    pub verbose: bool,
    pub workspace_root: Option<String>,
    pub workspace_label: String,
    pub static_events: Vec<TimelineEvent>,
    pub active_events: Vec<TimelineEvent>,
    pub ui: UiState,
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// Decodes one event of a golden's pool, putting the shared runtime back into run events.
pub fn decode_event(event: &Value, runtime: &Value) -> TimelineEvent {
    let mut event = event.clone();
    if event["type"] == "run" {
        event["runtime"] = runtime.clone();
    }
    serde_json::from_value(event.clone())
        .unwrap_or_else(|error| panic!("event does not decode ({error}): {event}"))
}

pub fn summary_of(value: &Value) -> Option<RuntimeSummary> {
    if value.is_null() {
        return None;
    }
    let field = |name: &str| value[name].as_str().unwrap_or("").to_string();
    Some(RuntimeSummary {
        provider_label: field("providerLabel"),
        model: field("model"),
        model_label: text(&value["modelLabel"]),
        reasoning_label: field("reasoningLabel"),
        context_label: text(&value["contextLabel"]),
        mode_label: field("modeLabel"),
        sandbox_label: field("sandboxLabel"),
        approval_label: field("approvalLabel"),
        network_label: field("networkLabel"),
        writable_roots_label: field("writableRootsLabel"),
    })
}

impl Owned {
    /// Decodes `props`; event indexes refer into `events`.
    pub fn decode(props: &Value, events: &[Value], runtime: &Value) -> Owned {
        let indexes = |name: &str| -> Vec<TimelineEvent> {
            props[name]
                .as_array()
                .map(|list| {
                    list.iter()
                        .map(|index| {
                            decode_event(&events[index.as_u64().unwrap_or(0) as usize], runtime)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let composer: Vec<String> = props["composer"]
            .as_array()
            .map(|lines| lines.iter().filter_map(text).collect())
            .unwrap_or_default();
        Owned {
            cols: props["cols"].as_u64().unwrap_or(80) as usize,
            rows: props["rows"].as_u64().unwrap_or(24) as usize,
            composer_rows: composer.len(),
            composer: Some(TextNode::new(composer.join("\n")).into()),
            notice: text(&props["notice"]),
            logo_style: StartupLogoStyle::from_id(props["logoStyle"].as_str().unwrap_or("normal"))
                .expect("logo style"),
            middle_line: StartupHeaderMiddleLine::from_id(
                props["middleLine"].as_str().unwrap_or("provider"),
            )
            .expect("middle line"),
            usage_label: text(&props["usageLabel"]),
            model_label: text(&props["modelLabel"]),
            summary: summary_of(&props["summary"]),
            theme: props["theme"].as_str().unwrap_or("dark").to_string(),
            startup_animation: props["startupAnimation"].as_bool().unwrap_or(false),
            visible: props["visible"].as_bool().unwrap_or(true),
            clear_count: props["clearCount"].as_u64().unwrap_or(0),
            repaint_generation: props["repaintGeneration"].as_u64().unwrap_or(0),
            verbose: props["verbose"].as_bool().unwrap_or(false),
            workspace_root: text(&props["workspaceRoot"]),
            workspace_label: props["workspaceLabel"].as_str().unwrap_or("").to_string(),
            static_events: indexes("staticEvents"),
            active_events: indexes("activeEvents"),
            ui: serde_json::from_value(props["ui"].clone()).expect("ui state"),
        }
    }

    /// The props the shell is drawn with.
    pub fn props<'a>(&'a self, host: &'a Host) -> TranscriptShellProps<'a> {
        TranscriptShellProps {
            layout: create_terminal_viewport(
                u16::try_from(self.cols).ok(),
                u16::try_from(self.rows).ok(),
                None,
                false,
            ),
            auth_state: CodexAuthState::Authenticated,
            workspace_label: &self.workspace_label,
            workspace_root: self.workspace_root.as_deref(),
            runtime_summary: self.summary.as_ref(),
            logo_style: self.logo_style,
            startup_animation: self.startup_animation,
            startup_header_middle_line: self.middle_line,
            startup_model_label: self.model_label.as_deref(),
            startup_usage_label: self.usage_label.as_deref(),
            static_events: &self.static_events,
            static_version: 0,
            active_events: &self.active_events,
            ui_state: &self.ui,
            composer: self.composer.as_ref(),
            composer_rows: Some(self.composer_rows),
            notice: self.notice.as_deref(),
            verbose_mode: self.verbose,
            clear_count: self.clear_count,
            repaint_generation: self.repaint_generation,
            visible: self.visible,
            logo_image_id: None,
            theme: Theme::built_in(&self.theme).unwrap_or_else(|| panic!("theme {}", self.theme)),
            theme_name: &self.theme,
            is_tty: true,
            host,
        }
    }
}

/// One frame the stand-in loop drew.
#[derive(Debug, Clone)]
pub struct Played {
    pub frame: TranscriptFrame,
    /// The rows written into scrollback by this frame.
    pub written: Vec<Line>,
}

/// The application loop's stand-in around one [`TranscriptState`].
pub struct Player {
    pub state: TranscriptState,
    pub caches: TimelineMeasureCaches,
    pub clock: ManualClock,
    pub host: Host,
    /// The finished events last drawn and their number, as the application counts them.
    static_events: (Vec<TimelineEvent>, u64),
}

impl Player {
    pub fn new() -> Player {
        Player {
            state: TranscriptState::new(),
            caches: TimelineMeasureCaches::new(),
            clock: ManualClock::new(1_000_000.0),
            host: host(),
            static_events: (Vec::new(), 0),
        }
    }

    fn render(&mut self, owned: &Owned) -> Played {
        if self.static_events.0 != owned.static_events {
            self.static_events = (owned.static_events.clone(), self.static_events.1 + 1);
        }
        let mut props = owned.props(&self.host);
        props.static_version = self.static_events.1;
        let frame = self
            .state
            .render(&props, &self.clock, &mut self.caches)
            .expect("render");
        let history = self.state.history();
        let written = history[history.len() - frame.history_written..].to_vec();
        Played { frame, written }
    }

    /// Draws `owned` once without letting any timed work run.
    pub fn show(&mut self, owned: &Owned) -> Vec<Played> {
        vec![self.render(owned)]
    }

    /// Moves the clock to `now`, runs the timed work that is due and draws once when the
    /// state asks to; the frames that changed something.
    pub fn tick(&mut self, owned: &Owned, now: f64) -> Vec<Played> {
        let current = self.clock.now_ms();
        if now > current {
            self.clock
                .advance(Duration::from_secs_f64((now - current) / 1000.0));
        }
        self.state
            .step(&self.clock, &mut self.caches, &self.host)
            .expect("step");
        if self.state.needs_render() {
            vec![self.render(owned)]
        } else {
            Vec::new()
        }
    }

    /// Draws `owned`, then runs the timed work that follows (history preparation) to its end,
    /// drawing again whenever the state asks. Frames that repeat the previous live rows and
    /// write nothing are dropped, as the reference's recording does.
    pub fn play(&mut self, owned: &Owned) -> Vec<Played> {
        let mut frames = vec![self.render(owned)];
        for _ in 0..10_000 {
            let Some(due) = self.state.next_deadline() else {
                break;
            };
            let now = self.clock.now_ms();
            if due > now {
                self.clock
                    .advance(Duration::from_secs_f64((due - now) / 1000.0));
            }
            self.state
                .step(&self.clock, &mut self.caches, &self.host)
                .expect("step");
            if self.state.needs_render() {
                frames.push(self.render(owned));
            }
        }
        let mut kept: Vec<Played> = Vec::new();
        for (index, played) in frames.into_iter().enumerate() {
            if index > 0
                && let Some(last) = kept.last()
                && played.written.is_empty()
                && !played.frame.history_reset
                && played.frame.live == last.frame.live
            {
                continue;
            }
            kept.push(played);
        }
        kept
    }
}

/// Lines as the escape string the reference writes for them.
pub fn lines_ansi(lines: &[Line]) -> String {
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        encode_line(line, ColorDepth::TrueColor, &mut out);
    }
    out
}

/// What the reference wrote for one frame.
pub struct Recorded {
    pub static_text: String,
    pub reset: bool,
    pub live: String,
}

impl Recorded {
    pub fn decode(frame: &Value) -> Recorded {
        Recorded {
            static_text: frame["static"].as_str().unwrap_or("").to_string(),
            reset: frame["reset"].as_bool().unwrap_or(false),
            live: frame["live"].as_str().unwrap_or("").to_string(),
        }
    }
}

/// Compares two escape strings cell for cell. Returns the differences (empty when equal).
pub fn cell_differences(got: &str, want: &str, columns: usize) -> (Vec<String>, String, String) {
    if got == want {
        return (Vec::new(), String::new(), String::new());
    }
    let rows = (got.split('\n').count().max(want.split('\n').count()) + 1) as u16;
    let columns = u16::try_from(columns.max(1)).unwrap_or(u16::MAX);
    let got_grid = Grid::from_ansi(got, columns, rows);
    let want_grid = Grid::from_ansi(want, columns, rows);
    let differences = got_grid.differences(&want_grid, 6);
    (
        differences,
        got_grid.text().join("\n"),
        want_grid.text().join("\n"),
    )
}

/// Checks what `played` wrote against `want`: the scrollback rows and the live rows.
/// `reset_seen` is `None` to skip the reset check, else whether an earlier silent frame had
/// already reset the history (Ink reports a reset with the next frame it writes).
pub fn check_played(
    report: &mut Report,
    what: impl Fn() -> String,
    played: &Played,
    want: &Recorded,
    columns: usize,
    reset_seen: Option<bool>,
) {
    let static_got = {
        let mut text = lines_ansi(&played.written);
        if !played.written.is_empty() {
            text.push('\n');
        }
        text
    };
    let static_want = want.static_text.trim_end_matches('\n').to_string();
    let static_got_trimmed = static_got.trim_end_matches('\n').to_string();
    let (differences, got_text, want_text) =
        cell_differences(&static_got_trimmed, &static_want, columns);
    report.check(
        || {
            format!(
                "{}: scrollback rows\n--- got\n{got_text}\n--- want\n{want_text}",
                what()
            )
        },
        differences,
        Vec::<String>::new(),
    );
    // Ink clears its static buffer only when it held something, while the main screen
    // always starts a new generation on a remount, so only a reset Ink saw is required.
    if let Some(carried) = reset_seen
        && want.reset
    {
        report.check(
            || format!("{}: history reset", what()),
            played.frame.history_reset || carried,
            true,
        );
    }
    let live_got = lines_ansi(&played.frame.live);
    let (differences, got_text, want_text) = cell_differences(&live_got, &want.live, columns);
    report.check(
        || {
            format!(
                "{}: live rows\n--- got\n{got_text}\n--- want\n{want_text}",
                what()
            )
        },
        differences,
        Vec::<String>::new(),
    );
}

/// Replays one golden file of steps with recorded frames (`{cases: [{name, steps: [{note,
/// props, frames}]}]}`) and returns how many frames were compared.
pub fn replay_file(file: &str, report: &mut Report) -> usize {
    let golden: Value = ubume_testkit::load_golden("ui", file);
    let run_runtime = &golden["runRuntime"];
    let events: Vec<Value> = golden["events"].as_array().expect("events").clone();
    let mut checks = 0;
    for case in golden["cases"].as_array().expect("cases") {
        let name = format!("{file}: {}", case["name"].as_str().unwrap_or(""));
        let mut player = Player::new();
        let mut carried = false;
        for (number, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            let owned = Owned::decode(&step["props"], &events, run_runtime);
            let played = player.play(&owned);
            let note = step["note"].as_str().unwrap_or("").to_string();
            let wanted = step["frames"].as_array().expect("frames");
            let what = || format!("{name} step {number} ({note})");
            if wanted.is_empty() {
                carried |= played.iter().any(|frame| frame.frame.history_reset);
                report.check(
                    || format!("{}: writes nothing when Ink wrote nothing", what()),
                    played[0].written.len(),
                    0,
                );
                continue;
            }
            report.check(
                || format!("{}: frame count", what()),
                played.len(),
                wanted.len(),
            );
            for (index, (got, want)) in played.iter().zip(wanted).enumerate() {
                checks += 1;
                check_played(
                    report,
                    || format!("{} frame {index}", what()),
                    got,
                    &Recorded::decode(want),
                    owned.cols,
                    (number > 0).then_some(carried && index == 0),
                );
            }
            carried = false;
        }
    }
    checks
}
