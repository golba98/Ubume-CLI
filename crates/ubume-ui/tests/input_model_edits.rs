//! Replays the long composer editing sessions dumped by `parity/ui/input_model_edits.ts`,
//! driving the editing functions the way the composer does and comparing the whole draft,
//! sticky column, kill buffer, viewport and rendered cursor row after every step.

use serde::Deserialize;
use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment};
use ubume_testkit::{Report, load_golden};
use ubume_text::js;
use ubume_ui::chrome::composer::composer_editing::{
    DraftState, SubmitContext, SubmitResolution, complete_slash_command, delete_draft_backward,
    delete_draft_forward, insert_file_token, kill_draft_text, move_draft_left, move_draft_right,
    resolve_submit,
};
use ubume_ui::chrome::composer::composer_keymap::{DeleteIntent, Key};
use ubume_ui::chrome::composer::history_search::{
    HistorySearchState, HistorySearchStep, step_history_search,
};
use ubume_ui::input::input_buffer::{
    Draft, InputUndo, InputViewportParams, create_input_row_window, create_input_viewport,
    insert_input_text, line_boundary, normalize_cursor_offset, normalize_input_text,
    search_history, vertical_cursor, word_boundary,
};
use ubume_ui::input::pasted_content::{AtomicTokenIds, is_large_paste};
use ubume_ui::input::slash_commands::get_slash_command_suggestions;

/// `Date.now()` as the parity script pinned it before loading the reference.
const PINNED_NOW: f64 = 1_765_000_000_000.0;

type After = (
    String,
    usize,
    Option<usize>,
    String,
    usize,
    usize,
    usize,
    usize,
    String,
    String,
    String,
    usize,
);

#[derive(Deserialize)]
struct SearchKey {
    input: String,
    escape: bool,
    #[serde(rename = "return")]
    return_key: bool,
    ctrl: bool,
    meta: bool,
    backspace: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: String,
    now: f64,
    text: Option<String>,
    image: Option<bool>,
    name: Option<String>,
    selected_index: Option<usize>,
    resolution: Option<String>,
    intent: Option<String>,
    keys: Option<Vec<SearchKey>>,
    width: Option<usize>,
    after: After,
}

#[derive(Deserialize)]
struct Script {
    width: usize,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    history: Vec<String>,
    scripts: Vec<Script>,
}

/// The composer's editing state, as the composer hook keeps it.
struct Composer<'a> {
    ids: &'a mut AtomicTokenIds,
    undo: InputUndo,
    value: String,
    cursor: usize,
    desired: Option<usize>,
    kill: String,
    now: f64,
    scroll_row: usize,
    width: usize,
}

impl Composer<'_> {
    fn draft(&self) -> DraftState {
        DraftState {
            value: self.value.clone(),
            cursor: self.cursor,
        }
    }

    fn commit(&mut self, value: &str, cursor: usize) {
        let value = normalize_input_text(value);
        let cursor = normalize_cursor_offset(&value, cursor);
        let after = Draft {
            value: value.clone(),
            cursor,
        };
        self.undo.record(&self.draft(), &after, self.now);
        self.value = value;
        self.cursor = cursor;
    }

    fn commit_draft(&mut self, draft: DraftState) {
        self.commit(&draft.value, draft.cursor);
    }

    fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let next = insert_input_text(&self.value, self.cursor, text);
        self.commit(&next.value, next.cursor_offset);
    }

    fn insert_paste(&mut self, text: &str) {
        let pasted = normalize_input_text(text);
        if is_large_paste(&pasted) {
            let token = self.ids.create_pasted_content_token(&pasted);
            self.insert_text(&token);
        } else {
            self.insert_text(&pasted);
        }
    }

    fn show_suggestions(&self) -> bool {
        self.value.starts_with('/') && !self.value.contains(' ')
    }
}

/// `/@([^\s@]*)$/u` against the text before the cursor.
fn file_query(before: &str) -> Option<&str> {
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    (!query.chars().any(js::is_whitespace)).then_some(query)
}

#[test]
fn editing_sessions_match_the_reference() {
    let golden: Golden = load_golden("ui", "input_model_edits.json");
    let mut report = Report::default();
    let mut ids = AtomicTokenIds::new(PINNED_NOW);

    for (script_index, script) in golden.scripts.iter().enumerate() {
        let mut composer = Composer {
            ids: &mut ids,
            undo: InputUndo::new(),
            value: String::new(),
            cursor: 0,
            desired: None,
            kill: String::new(),
            now: 0.0,
            scroll_row: 0,
            width: script.width,
        };
        for (step_index, step) in script.steps.iter().enumerate() {
            composer.now = step.now;
            let draft = composer.draft();
            let text = step.text.as_deref().unwrap_or("");
            match step.op.as_str() {
                "type" | "typeCommand" | "typeBackslash" => {
                    composer.desired = None;
                    composer.insert_text(text);
                }
                "paste" => {
                    composer.desired = None;
                    composer.insert_paste(text);
                }
                "chip" => {
                    let name = step.name.clone().unwrap_or_default();
                    let token = if step.image == Some(true) {
                        composer
                            .ids
                            .create_image_attachment_token(&ProviderImageAttachment {
                                path: format!("/tmp/{name}"),
                                media_type: ImageMediaType::Png,
                                name: name.clone(),
                                bytes: 1,
                            })
                    } else {
                        composer
                            .ids
                            .create_atomic_content_token(&format!("[File: {name}]"))
                    };
                    composer.insert_text(&token);
                }
                "left" | "ctrlB" => {
                    composer.desired = None;
                    composer.commit(&draft.value, move_draft_left(&draft.value, draft.cursor));
                }
                "right" | "ctrlF" => {
                    composer.desired = None;
                    composer.commit(&draft.value, move_draft_right(&draft.value, draft.cursor));
                }
                "home" | "ctrlA" | "end" | "ctrlE" => {
                    composer.desired = None;
                    let end = matches!(step.op.as_str(), "end" | "ctrlE");
                    composer.commit(&draft.value, line_boundary(&draft.value, draft.cursor, end));
                }
                "wordLeft" | "wordRight" => {
                    composer.desired = None;
                    let direction = if step.op == "wordLeft" { -1 } else { 1 };
                    composer.commit(
                        &draft.value,
                        word_boundary(&draft.value, draft.cursor, direction, false),
                    );
                }
                "killW" | "killU" | "killK" => {
                    let shortcut = step.op[4..].to_lowercase();
                    let next = kill_draft_text(&draft, &shortcut);
                    composer.kill = next.killed;
                    composer.commit(&next.value, next.cursor);
                }
                "yank" => {
                    let kill = composer.kill.clone();
                    composer.insert_text(&kill);
                }
                "undo" => {
                    if let Some(previous) = composer.undo.undo() {
                        composer.value = previous.value;
                        composer.cursor = previous.cursor;
                    }
                }
                "backspace" => {
                    composer.desired = None;
                    composer.commit_draft(delete_draft_backward(&draft));
                }
                "delete" | "rawBackspace" => {
                    composer.desired = None;
                    let intent = match step.intent.as_deref() {
                        Some("backspace") => Some(DeleteIntent::Backspace),
                        Some("delete") => Some(DeleteIntent::Delete),
                        _ => None,
                    };
                    composer.commit_draft(delete_draft_forward(&draft, intent));
                }
                "newline" => composer.insert_text("\n"),
                "up" | "down" => {
                    let direction = if step.op == "up" { -1 } else { 1 };
                    let next = vertical_cursor(
                        &draft.value,
                        draft.cursor,
                        composer.width,
                        direction,
                        composer.desired,
                    );
                    composer.desired = Some(next.column);
                    if next.boundary {
                        composer.desired = None;
                    } else {
                        composer.commit(&draft.value, next.cursor);
                    }
                }
                "submit" => {
                    composer.desired = None;
                    let suggestions = get_slash_command_suggestions(&draft.value);
                    let resolution = resolve_submit(SubmitContext {
                        draft: &draft,
                        show_suggestions: composer.show_suggestions(),
                        suggestions: &suggestions,
                        selected_index: step.selected_index.unwrap_or(0),
                    });
                    let kind = match &resolution {
                        SubmitResolution::ContinueLine(_) => "continue-line",
                        SubmitResolution::CompleteCommand(_) => "complete-command",
                        SubmitResolution::Submit => "submit",
                        SubmitResolution::Ignore => "ignore",
                    };
                    report.check(
                        || format!("script {script_index} step {step_index}: submit resolution"),
                        Some(kind),
                        step.resolution.as_deref(),
                    );
                    match resolution {
                        SubmitResolution::ContinueLine(next)
                        | SubmitResolution::CompleteCommand(next) => composer.commit_draft(next),
                        SubmitResolution::Submit => {
                            composer.value.clear();
                            composer.cursor = 0;
                        }
                        SubmitResolution::Ignore => {}
                    }
                }
                "acceptFile" => {
                    composer.desired = None;
                    let before = js::slice(&draft.value, 0, draft.cursor as i64);
                    if let Some(query) = file_query(before) {
                        let label = if query.is_empty() { "x" } else { query };
                        let token = composer
                            .ids
                            .create_atomic_content_token(&format!("[File: {label}]"));
                        composer.commit_draft(insert_file_token(&draft, query, &token));
                    }
                }
                "acceptCommand" => {
                    composer.desired = None;
                    let suggestions = get_slash_command_suggestions(&draft.value);
                    let selected = composer
                        .show_suggestions()
                        .then(|| suggestions.get(step.selected_index.unwrap_or(0)))
                        .flatten();
                    if let Some(selected) = selected {
                        composer.commit_draft(complete_slash_command(selected.cmd));
                    }
                }
                "search" => {
                    let original = draft.clone();
                    let mut state = HistorySearchState::default();
                    if let Some(opened) = search_history(&golden.history, "", 0) {
                        composer.commit(opened, js::utf16_len(opened));
                    }
                    for press in step.keys.as_deref().unwrap_or_default() {
                        let key = Key {
                            escape: press.escape,
                            return_key: press.return_key,
                            ctrl: press.ctrl,
                            meta: press.meta,
                            backspace: press.backspace,
                            ..Key::default()
                        };
                        match step_history_search(&state, &press.input, &key, &golden.history) {
                            HistorySearchStep::Cancel => {
                                composer.commit(&original.value, original.cursor);
                                break;
                            }
                            HistorySearchStep::Accept => break,
                            HistorySearchStep::Update { state: next, found } => {
                                state = next;
                                if let Some(found) = found {
                                    composer.commit(&found, js::utf16_len(&found));
                                }
                            }
                            HistorySearchStep::Ignore => {}
                        }
                    }
                }
                "resize" => composer.width = step.width.unwrap_or(composer.width),
                other => panic!("unknown op {other}"),
            }

            let viewport = create_input_viewport(InputViewportParams {
                text: &composer.value,
                cursor_offset: composer.cursor,
                width: composer.width,
                max_visible_rows: 5,
                scroll_row: Some(composer.scroll_row),
            });
            composer.scroll_row = viewport.scroll_row;
            let row_text = viewport
                .visible_rows
                .get(viewport.cursor_row - viewport.scroll_row)
                .map_or("", |row| row.text.as_str());
            let window = create_input_row_window(
                row_text,
                composer.width,
                Some(viewport.cursor_column as f64),
            );
            let got: After = (
                composer.value.clone(),
                composer.cursor,
                composer.desired,
                composer.kill.clone(),
                composer.scroll_row,
                viewport.cursor_row,
                viewport.cursor_column,
                viewport.rows.len(),
                window.before,
                window.current,
                window.after,
                window.cursor_column,
            );
            report.check(
                || {
                    format!(
                        "script {script_index} step {step_index} ({}) from {:?} at {}",
                        step.op, draft.value, draft.cursor
                    )
                },
                &got,
                &step.after,
            );
        }
    }
    report.finish("editing sessions");
}
