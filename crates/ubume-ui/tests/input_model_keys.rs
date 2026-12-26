//! Replays the key-handling goldens dumped by `parity/ui/input_model_keys.ts` and the paste
//! reassembly scripts dumped by `parity/ui/input_model_paste_assembler.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::composer::composer_editing::{
    DraftState, SubmitContext, SubmitResolution, resolve_submit,
};
use ubume_ui::chrome::composer::composer_keymap::{
    BRACKETED_PASTE_END, BRACKETED_PASTE_START, CTRL_ALT_P_ESCAPE_SEQUENCE, CTRL_M_ESCAPE_SEQUENCE,
    ComposerKeyContext, DeleteIntent, Key, PASTE_CHUNK_CANDIDATE_MIN, PASTE_CHUNK_SETTLE_MS,
    composer_keymap, is_backtab_sequence, resolve_delete_intent_from_raw_input,
};
use ubume_ui::chrome::composer::history_search::{
    HistorySearchState, HistorySearchStep, step_history_search,
};
use ubume_ui::chrome::composer::paste_assembler::{PasteAssembler, PasteOutput};
use ubume_ui::input::focus::{FocusTargetId, get_focus_target_for_screen_id};
use ubume_ui::input::slash_commands::{SLASH_COMMANDS, get_slash_command_suggestions};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Context {
    mouse_event: bool,
    backtab_event: bool,
    ctrl_m_event: bool,
    ctrl_alt_p_event: bool,
    search_query: Option<String>,
    file_suggestion_count: usize,
    file_query: Option<String>,
    show_suggestions: bool,
    suggestion_count: usize,
    chord: bool,
}

#[derive(Deserialize)]
struct KeyCase {
    input: String,
    pressed: Vec<String>,
    ctx: Context,
    action: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCase {
    raw: String,
    delete_intent: Option<String>,
    backtab: bool,
    ctrl_m: bool,
    ctrl_alt_p: bool,
    paste_start: Option<usize>,
    paste_end: Option<usize>,
}

#[derive(Deserialize, Clone)]
struct SearchState {
    query: String,
    offset: usize,
}

#[derive(Deserialize)]
struct SearchKey {
    escape: bool,
    #[serde(rename = "return")]
    return_key: bool,
    ctrl: bool,
    meta: bool,
    backspace: bool,
}

#[derive(Deserialize)]
struct SearchStep {
    kind: String,
    state: Option<SearchState>,
    #[serde(rename = "match")]
    found: Option<String>,
}

#[derive(Deserialize)]
struct HistoryCase {
    items: Vec<String>,
    state: SearchState,
    input: String,
    key: SearchKey,
    step: SearchStep,
}

#[derive(Deserialize)]
struct Command {
    cmd: String,
    desc: String,
    aliases: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct SlashCase {
    prefix: String,
    suggestions: Vec<String>,
}

#[derive(Deserialize, Debug, PartialEq)]
struct GoldenDraft {
    value: String,
    cursor: usize,
}

#[derive(Deserialize)]
struct Resolution {
    kind: String,
    draft: Option<GoldenDraft>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmitCase {
    value: String,
    cursor: usize,
    suggestion_source: String,
    show_suggestions: bool,
    selected_index: usize,
    resolution: Resolution,
}

#[derive(Deserialize)]
struct FocusCase {
    screen: String,
    target: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Constants {
    paste_chunk_candidate_min: usize,
    paste_chunk_settle_ms: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    constants: Constants,
    keys: Vec<KeyCase>,
    raw_cases: Vec<RawCase>,
    history: Vec<HistoryCase>,
    slash_commands: Vec<Command>,
    slash: Vec<SlashCase>,
    submit: Vec<SubmitCase>,
    focus_ids: indexmap::IndexMap<String, String>,
    focus: Vec<FocusCase>,
}

fn key_from(pressed: &[String]) -> Key {
    let mut key = Key::default();
    for field in pressed {
        let flag = match field.as_str() {
            "upArrow" => &mut key.up_arrow,
            "downArrow" => &mut key.down_arrow,
            "leftArrow" => &mut key.left_arrow,
            "rightArrow" => &mut key.right_arrow,
            "pageDown" => &mut key.page_down,
            "pageUp" => &mut key.page_up,
            "home" => &mut key.home,
            "end" => &mut key.end,
            "return" => &mut key.return_key,
            "escape" => &mut key.escape,
            "ctrl" => &mut key.ctrl,
            "shift" => &mut key.shift,
            "tab" => &mut key.tab,
            "backspace" => &mut key.backspace,
            "delete" => &mut key.delete,
            "meta" => &mut key.meta,
            "super" => &mut key.super_key,
            "hyper" => &mut key.hyper,
            "capsLock" => &mut key.caps_lock,
            "numLock" => &mut key.num_lock,
            other => panic!("unknown key field {other}"),
        };
        *flag = true;
    }
    key
}

fn utf16_index(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

#[test]
fn key_handling_matches_the_reference() {
    let golden: Golden = load_golden("ui", "input_model_keys.json");
    let mut report = Report::default();

    report.check(
        || "paste constants".to_string(),
        (PASTE_CHUNK_CANDIDATE_MIN, PASTE_CHUNK_SETTLE_MS),
        (
            golden.constants.paste_chunk_candidate_min,
            golden.constants.paste_chunk_settle_ms,
        ),
    );

    for case in &golden.keys {
        let key = key_from(&case.pressed);
        let ctx = ComposerKeyContext {
            mouse_event: case.ctx.mouse_event,
            backtab_event: case.ctx.backtab_event,
            ctrl_m_event: case.ctx.ctrl_m_event,
            ctrl_alt_p_event: case.ctx.ctrl_alt_p_event,
            search_query: case.ctx.search_query.as_deref(),
            file_suggestion_count: case.ctx.file_suggestion_count,
            file_query: case.ctx.file_query.as_deref(),
            show_suggestions: case.ctx.show_suggestions,
            suggestion_count: case.ctx.suggestion_count,
            chord: case.ctx.chord,
        };
        report.check(
            || format!("keymap {:?} with {:?}", case.input, case.pressed),
            composer_keymap(&case.input, &key, &ctx).id(),
            case.action.as_str(),
        );
    }

    for case in &golden.raw_cases {
        let what = |name: &str| format!("{name} {:?}", case.raw);
        report.check(
            || what("delete intent"),
            resolve_delete_intent_from_raw_input(&case.raw).map(|intent| match intent {
                DeleteIntent::Backspace => "backspace",
                DeleteIntent::Delete => "delete",
            }),
            case.delete_intent.as_deref(),
        );
        report.check(
            || what("backtab"),
            is_backtab_sequence(&case.raw),
            case.backtab,
        );
        report.check(
            || what("ctrl+m"),
            CTRL_M_ESCAPE_SEQUENCE.is_match(&case.raw),
            case.ctrl_m,
        );
        report.check(
            || what("ctrl+alt+p"),
            CTRL_ALT_P_ESCAPE_SEQUENCE.is_match(&case.raw),
            case.ctrl_alt_p,
        );
        report.check(
            || what("paste start"),
            BRACKETED_PASTE_START
                .find(&case.raw)
                .map(|found| utf16_index(&case.raw, found.start())),
            case.paste_start,
        );
        report.check(
            || what("paste end"),
            BRACKETED_PASTE_END
                .find(&case.raw)
                .map(|found| utf16_index(&case.raw, found.start())),
            case.paste_end,
        );
    }

    for case in &golden.history {
        let key = Key {
            escape: case.key.escape,
            return_key: case.key.return_key,
            ctrl: case.key.ctrl,
            meta: case.key.meta,
            backspace: case.key.backspace,
            ..Key::default()
        };
        let state = HistorySearchState {
            query: case.state.query.clone(),
            offset: case.state.offset,
        };
        let got = match step_history_search(&state, &case.input, &key, &case.items) {
            HistorySearchStep::Cancel => ("cancel", None, None),
            HistorySearchStep::Accept => ("accept", None, None),
            HistorySearchStep::Ignore => ("ignore", None, None),
            HistorySearchStep::Update { state, found } => {
                ("update", Some((state.query, state.offset)), found)
            }
        };
        report.check(
            || {
                format!(
                    "history step {:?} with {:?} over {:?}",
                    case.state.query, case.input, case.items
                )
            },
            got,
            (
                case.step.kind.as_str(),
                case.step
                    .state
                    .clone()
                    .map(|state| (state.query, state.offset)),
                case.step.found.clone(),
            ),
        );
    }

    report.check(
        || "slash command catalog".to_string(),
        SLASH_COMMANDS
            .iter()
            .map(|command| {
                (
                    command.cmd.to_string(),
                    command.desc.to_string(),
                    command
                        .aliases
                        .iter()
                        .map(|alias| alias.to_string())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
        golden
            .slash_commands
            .iter()
            .map(|command| {
                (
                    command.cmd.clone(),
                    command.desc.clone(),
                    command.aliases.clone().unwrap_or_default(),
                )
            })
            .collect(),
    );
    for case in &golden.slash {
        report.check(
            || format!("suggestions for {:?}", case.prefix),
            get_slash_command_suggestions(&case.prefix)
                .iter()
                .map(|command| command.cmd.to_string())
                .collect::<Vec<_>>(),
            case.suggestions.clone(),
        );
    }

    for case in &golden.submit {
        let draft = DraftState {
            value: case.value.clone(),
            cursor: case.cursor,
        };
        let suggestions = get_slash_command_suggestions(&case.suggestion_source);
        let got = match resolve_submit(SubmitContext {
            draft: &draft,
            show_suggestions: case.show_suggestions,
            suggestions: &suggestions,
            selected_index: case.selected_index,
        }) {
            SubmitResolution::ContinueLine(next) => ("continue-line", Some(next)),
            SubmitResolution::CompleteCommand(next) => ("complete-command", Some(next)),
            SubmitResolution::Submit => ("submit", None),
            SubmitResolution::Ignore => ("ignore", None),
        };
        report.check(
            || {
                format!(
                    "submit {:?} at {} with suggestions for {:?}, shown {}, selected {}",
                    case.value,
                    case.cursor,
                    case.suggestion_source,
                    case.show_suggestions,
                    case.selected_index
                )
            },
            (
                got.0,
                got.1.map(|draft| GoldenDraft {
                    value: draft.value,
                    cursor: draft.cursor,
                }),
            ),
            (
                case.resolution.kind.as_str(),
                case.resolution.draft.as_ref().map(|draft| GoldenDraft {
                    value: draft.value.clone(),
                    cursor: draft.cursor,
                }),
            ),
        );
    }

    report.check(
        || "focus ids".to_string(),
        FocusTargetId::ALL
            .iter()
            .map(|id| id.id().to_string())
            .collect::<Vec<_>>(),
        golden.focus_ids.values().cloned().collect(),
    );
    for case in &golden.focus {
        report.check(
            || format!("focus for {:?}", case.screen),
            get_focus_target_for_screen_id(&case.screen).id(),
            case.target.as_str(),
        );
    }

    report.finish("key handling");
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum AssemblerOp {
    Feed {
        chunk: String,
        events: Vec<(String, String)>,
        pending: Option<f64>,
    },
    Fire {
        events: Vec<(String, String)>,
        pending: Option<f64>,
    },
    Dispose {
        events: Vec<(String, String)>,
        pending: Option<f64>,
    },
}

#[derive(Deserialize)]
struct AssemblerGolden {
    scripts: Vec<Vec<AssemblerOp>>,
}

#[test]
fn paste_reassembly_matches_the_reference() {
    let golden: AssemblerGolden = load_golden("ui", "input_model_paste_assembler.json");
    let mut report = Report::default();
    for (script_index, script) in golden.scripts.iter().enumerate() {
        let mut assembler = PasteAssembler::new();
        for (step_index, op) in script.iter().enumerate() {
            // Feeds all happen at time zero; the timer runs only when the script fires it.
            let (output, events, pending, what) = match op {
                AssemblerOp::Feed {
                    chunk,
                    events,
                    pending,
                } => (
                    assembler.feed(chunk, 0.0),
                    events,
                    pending,
                    format!("feed {chunk:?}"),
                ),
                AssemblerOp::Fire { events, pending } => {
                    (assembler.fire(), events, pending, "fire".to_string())
                }
                AssemblerOp::Dispose { events, pending } => {
                    assembler.dispose();
                    (Vec::new(), events, pending, "dispose".to_string())
                }
            };
            let got: Vec<(String, String)> = output
                .into_iter()
                .map(|event| match event {
                    PasteOutput::Text(text) => ("text".to_string(), text),
                    PasteOutput::Paste(text) => ("paste".to_string(), text),
                })
                .collect();
            report.check(
                || format!("script {script_index} step {step_index}: {what} events"),
                &got,
                events,
            );
            report.check(
                || format!("script {script_index} step {step_index}: {what} timer"),
                assembler.deadline(),
                *pending,
            );
        }
    }
    report.finish("paste reassembly");
}
