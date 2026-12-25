//! Replays `golden/ui/composer_keys_*.json`, dumped by `parity/ui/composer_keys.ts`: the
//! composer driven by generated sequences of terminal reads (keys, shortcuts in legacy and
//! kitty encodings, pastes split at random places, mouse reports, Escape, history searches,
//! chords, suggestion lists, undo and kill/yank), with a hand-moved clock. After every step the
//! frame (cell for cell), the draft, the cursor and the callbacks made, in order, must equal
//! what the reference's Ink and React produced.

mod panel_support;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_term::input::{InputParser, parse_input};
use ubume_testkit::{Report, golden_dir, load_golden};
use ubume_text::sanitize::sanitize_terminal_input;
use ubume_ui::chrome::bottom_composer::view;
use ubume_ui::chrome::composer::composer_model::{BottomComposerProps, InterruptHint};
use ubume_ui::chrome::composer::use_composer_input::{
    ComposerLive, ComposerRequest, ComposerState,
};
use ubume_ui::input::pasted_content::AtomicTokenIds;
use ubume_ui::layout::{content_width, create_layout_snapshot};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Config {
    cols: usize,
    rows: usize,
    theme: String,
    ui_state: UiState,
    history: Vec<String>,
    files: bool,
    value: String,
    cursor: usize,
    queue_count: usize,
    mode: String,
    model: String,
    #[serde(default)]
    external_cli_status: Option<String>,
    active_provider_id: String,
    show_busy_loader: bool,
}

#[derive(Deserialize)]
struct Initial {
    frame: String,
    value: String,
    cursor: usize,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct StepRecord {
    #[serde(default)]
    write: Option<String>,
    wait: f64,
    #[serde(default)]
    props: Option<Value>,
    #[serde(default)]
    blocked: Option<bool>,
    frame: String,
    value: String,
    cursor: usize,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Sequence {
    index: usize,
    config: Config,
    initial: Initial,
    steps: Vec<StepRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    epoch: f64,
    workspace_files: Vec<String>,
    sequences: Vec<Sequence>,
}

/// The application's session slice the composer edits: the draft and the prompt history.
#[derive(Clone)]
struct Session {
    value: String,
    cursor: usize,
    history: Vec<String>,
    history_index: i64,
    history_draft: Option<(String, usize)>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Session {
    fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = (self.history_index + 1).min(self.history.len() as i64 - 1);
        let value = self.history[next as usize].clone();
        if self.history_index == -1 {
            self.history_draft = Some((self.value.clone(), self.cursor));
        }
        self.history_index = next;
        self.cursor = utf16_len(&value);
        self.value = value;
    }

    fn history_down(&mut self) {
        if self.history_index <= 0 {
            self.history_index = -1;
            let (value, cursor) = self.history_draft.take().unwrap_or_default();
            self.value = value;
            self.cursor = cursor;
            return;
        }
        let next = self.history_index - 1;
        let value = self.history[next as usize].clone();
        self.history_index = next;
        self.cursor = utf16_len(&value);
        self.value = value;
    }

    fn submit(&mut self) {
        if !self.value.trim().is_empty() {
            let value = self.value.clone();
            self.history.retain(|entry| *entry != value);
            self.history.insert(0, value);
            self.history.truncate(50);
        }
        self.value.clear();
        self.cursor = 0;
        self.history_index = -1;
        self.history_draft = None;
    }
}

/// The owner of the composer, as `src/app` owns it, plus the part of Ink's focus manager that
/// serves the one focusable.
#[derive(Clone)]
struct Owner {
    base: BottomComposerProps,
    session: Session,
    drawn: BottomComposerProps,
    state: ComposerState,
    ids: AtomicTokenIds,
    workspace_files: Vec<String>,
    input_blocked: bool,
    /// Whether the composer holds Ink's active focus.
    focus: bool,
    /// Whether the composer's focusable is active (its `isActive`).
    focusable_active: bool,
}

fn base_props(config: &Config) -> BottomComposerProps {
    let layout =
        create_layout_snapshot(Some(config.cols as u16), Some(config.rows as u16), None).layout();
    let mut props = BottomComposerProps::new(layout, config.ui_state.clone());
    props.width = content_width(Some(config.cols as u16));
    props.theme_name = config.theme.clone();
    props.mode = config.mode.clone();
    props.model = config.model.clone();
    props.reasoning_level = "high".to_string();
    props.show_context = true;
    props.tokens_used = 1200.0;
    props.active_provider_id = config.active_provider_id.clone();
    props.external_cli_status = config
        .external_cli_status
        .as_deref()
        .map(|id| ExternalCliStatus::from_id(id).expect("cli status"));
    props.show_busy_loader = config.show_busy_loader;
    props.queue_count = config.queue_count;
    props.workspace_root = config.files.then(|| "<fixture>".to_string());
    props
}

impl Owner {
    fn new(config: &Config, ids: AtomicTokenIds, workspace_files: Vec<String>, now: f64) -> Owner {
        let base = base_props(config);
        let session = Session {
            value: config.value.clone(),
            cursor: config.cursor,
            history: config.history.clone(),
            history_index: -1,
            history_draft: None,
        };
        let mut owner = Owner {
            drawn: base.clone(),
            state: ComposerState::new(&base),
            base,
            session,
            ids,
            workspace_files,
            input_blocked: false,
            focus: true,
            focusable_active: true,
        };
        owner.draw(now);
        owner
    }

    /// The props of the next drawing.
    fn props(&self) -> BottomComposerProps {
        let mut props = self.base.clone();
        props.value = self.session.value.clone();
        props.cursor = self.session.cursor;
        props.history = self.session.history.clone();
        props.focused = self.focus && props.input_enabled;
        props
    }

    /// Draws until the composer's own state settles, as React re-renders until its effects
    /// stop asking for another pass.
    fn draw(&mut self, now: f64) {
        for _ in 0..16 {
            self.drawn = self.props();
            if !self.state.commit(&self.drawn, now) {
                return;
            }
        }
        panic!("the composer never settled");
    }

    fn live(&self, now: f64) -> ComposerLive {
        ComposerLive {
            input_blocked: self.input_blocked,
            ..ComposerLive::at(now)
        }
    }

    /// Carries out the composer's requests as the application and the logging stand-ins do.
    fn apply(&mut self, requests: Vec<ComposerRequest>) -> Vec<Value> {
        let mut calls = Vec::new();
        for request in requests {
            match request {
                ComposerRequest::ChangeInput { value, cursor } => {
                    calls.push(json!(["change", value, cursor]));
                    let safe = sanitize_terminal_input(&value);
                    self.session.cursor = cursor.min(utf16_len(&safe));
                    self.session.value = safe;
                }
                ComposerRequest::RegisterPaste { label, content } => {
                    calls.push(json!(["register-paste", label, content]));
                }
                ComposerRequest::PasteImage => calls.push(json!(["paste-image"])),
                ComposerRequest::Submit => {
                    calls.push(json!(["submit"]));
                    self.session.submit();
                }
                ComposerRequest::Interrupt => calls.push(json!(["interrupt"])),
                ComposerRequest::Redraw => calls.push(json!(["redraw"])),
                ComposerRequest::Transcript => calls.push(json!(["transcript"])),
                ComposerRequest::ExternalEditor => calls.push(json!(["external-editor"])),
                ComposerRequest::SendNow => calls.push(json!(["send-now"])),
                ComposerRequest::RegisterFile { token, path } => {
                    calls.push(json!(["register-file", token, path]));
                }
                ComposerRequest::Cancel => calls.push(json!(["cancel"])),
                ComposerRequest::HistoryUp => {
                    calls.push(json!(["history-up"]));
                    self.session.history_up();
                }
                ComposerRequest::HistoryDown => {
                    calls.push(json!(["history-down"]));
                    self.session.history_down();
                }
                ComposerRequest::OpenProviderPicker => calls.push(json!(["provider-picker"])),
                ComposerRequest::OpenModelPicker => calls.push(json!(["model-picker"])),
                ComposerRequest::CycleMode => calls.push(json!(["cycle-mode"])),
                ComposerRequest::Quit => calls.push(json!(["quit"])),
                ComposerRequest::ListWorkspaceFiles { request, .. } => {
                    self.state
                        .receive_workspace_files(request, Ok(self.workspace_files.clone()));
                }
            }
        }
        calls
    }

    /// Changes props the way the script's `props` step does.
    fn change_props(&mut self, patch: &Value) {
        let Some(patch) = patch.as_object() else {
            return;
        };
        for (name, value) in patch {
            match name.as_str() {
                "uiState" => {
                    self.base.ui_state = serde_json::from_value(value.clone()).expect("ui state");
                }
                "queueCount" => self.base.queue_count = value.as_u64().expect("count") as usize,
                "queuePaused" => self.base.queue_paused = value.as_bool().expect("flag"),
                "permissionPending" => {
                    self.base.permission_pending = value.as_bool().expect("flag");
                }
                "inputEnabled" => {
                    let enabled = value.as_bool().expect("flag");
                    // useFocus re-registers the focusable when autoFocus changes: leaving
                    // takes the focus away, entering gives it.
                    if enabled != self.base.input_enabled {
                        self.focus = enabled;
                        self.focusable_active = enabled;
                    }
                    self.base.input_enabled = enabled;
                }
                "interruptHint" => {
                    self.base.interrupt_hint = value
                        .as_str()
                        .map(|id| InterruptHint::from_id(id).expect("interrupt hint"));
                }
                other => panic!("unknown prop change {other}"),
            }
        }
    }
}

/// The stand-in for Ink's stdin handling and focus manager, with a clock the test moves.
struct Ink {
    parser: InputParser,
    now: f64,
}

impl Ink {
    /// Delivers one read's events: all keys are handled against the last drawing, then the
    /// composer is drawn.
    fn deliver(&mut self, owner: &mut Owner, events: Vec<String>) -> Vec<Value> {
        let mut calls = Vec::new();
        if events.is_empty() {
            return calls;
        }
        let rendered = owner.drawn.clone();
        let rendered_state_props = rendered.clone();
        for text in events {
            let parsed = parse_input(&text);
            // Ink's focus handling sees the event as the handlers do: Escape drops the
            // focus, Tab and Shift+Tab move it to the next focusable (this composer).
            if text == "\u{1b}" {
                owner.focus = false;
            } else if (text == "\t" || text == "\u{1b}[Z") && owner.focusable_active {
                owner.focus = true;
            }
            let live = owner.live(self.now);
            let requests = owner.state.key(
                &rendered_state_props,
                &parsed.input,
                &parsed.key,
                live,
                &mut owner.ids,
            );
            calls.extend(owner.apply(requests));
        }
        owner.draw(self.now);
        calls
    }

    fn fire(&mut self, owner: &mut Owner) -> Vec<Value> {
        let live = owner.live(self.now);
        let requests = owner.state.poll(&owner.drawn.clone(), live, &mut owner.ids);
        let calls = owner.apply(requests);
        owner.draw(self.now);
        calls
    }

    /// Writes one chunk (when given) at the current time, then lets `wait` milliseconds pass,
    /// firing the parser's Escape timer and the composer's timers in time order.
    fn step(&mut self, owner: &mut Owner, write: Option<&str>, wait: f64) -> Vec<Value> {
        let mut calls = Vec::new();
        if let Some(chunk) = write {
            owner.state.on_raw_chunk(chunk, self.now);
            let events: Vec<String> = self
                .parser
                .push_text(chunk, self.now)
                .into_iter()
                .map(|event| event.text().to_string())
                .collect();
            calls.extend(self.deliver(owner, events));
        }
        let target = self.now + wait;
        loop {
            let parser_due = self.parser.flush_deadline();
            let owner_due = owner.state.next_deadline(&owner.drawn, self.now);
            let next = match (parser_due, owner_due) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            if next > target {
                break;
            }
            self.now = self.now.max(next);
            if parser_due.is_some_and(|due| due <= next)
                && let Some(event) = self.parser.flush_due(self.now)
            {
                let text = event.text().to_string();
                calls.extend(self.deliver(owner, vec![text]));
                continue;
            }
            calls.extend(self.fire(owner));
        }
        self.now = target;
        calls
    }
}

#[test]
fn composer_key_sequences_match_the_reference() {
    let inherited = theme("dark");
    let mut report = Report::default();
    let mut ids: Option<AtomicTokenIds> = None;
    let mut steps_checked = 0;
    let mut part = 0;
    while golden_dir("ui")
        .join(format!("composer_keys_{part}.json"))
        .exists()
    {
        let golden: Golden = load_golden("ui", &format!("composer_keys_{part}.json"));
        let ids = ids.get_or_insert_with(|| AtomicTokenIds::new(golden.epoch));
        for sequence in &golden.sequences {
            let config = &sequence.config;
            let what = |step: &str| {
                format!(
                    "part {part} sequence {} ({}x{} {} {:?}) {step}",
                    sequence.index, config.cols, config.rows, config.theme, config.ui_state
                )
            };
            let mut owner = Owner::new(
                config,
                ids.clone(),
                golden.workspace_files.clone(),
                golden.epoch,
            );
            let mut ink = Ink {
                parser: InputParser::new(),
                now: golden.epoch,
            };
            let element = view(&owner.drawn, &owner.state, inherited, golden.epoch);
            check_frame(
                &mut report,
                || what("initial frame"),
                &element,
                config.cols,
                &sequence.initial.frame,
            );
            report.check(
                || what("initial draft"),
                (owner.session.value.clone(), owner.session.cursor),
                (sequence.initial.value.clone(), sequence.initial.cursor),
            );
            let _ = &sequence.initial.calls;
            for (index, step) in sequence.steps.iter().enumerate() {
                let label = format!(
                    "step {index} write {:?} wait {} props {:?} blocked {:?}",
                    step.write, step.wait, step.props, step.blocked
                );
                let mut calls = Vec::new();
                if let Some(patch) = &step.props {
                    owner.change_props(patch);
                    owner.draw(ink.now);
                }
                if let Some(blocked) = step.blocked {
                    owner.input_blocked = blocked;
                }
                calls.extend(ink.step(&mut owner, step.write.as_deref(), step.wait));
                let element = view(&owner.drawn, &owner.state, inherited, ink.now);
                check_frame(
                    &mut report,
                    || what(&format!("{label} frame")),
                    &element,
                    config.cols,
                    &step.frame,
                );
                report.check(
                    || what(&format!("{label} draft")),
                    (owner.session.value.clone(), owner.session.cursor),
                    (step.value.clone(), step.cursor),
                );
                report.check(
                    || what(&format!("{label} calls")),
                    calls,
                    step.calls.clone(),
                );
                steps_checked += 1;
            }
            owner.state.unmount();
            *ids = owner.ids.clone();
        }
        part += 1;
    }
    assert!(part > 0, "no composer_keys goldens");
    assert!(steps_checked > 3000, "only {steps_checked} steps replayed");
    report.finish("composer_keys");
}
