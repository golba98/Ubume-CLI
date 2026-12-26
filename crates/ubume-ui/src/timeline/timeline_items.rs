//! First stage of transcript rendering: session events become render items.
//!
//! Events are grouped into turns (by turn id) and standalone events, then decorated as keyed
//! [`RenderTimelineItem`]s with per-render state (turn opacity, run phase, pending question).
//! Item keys (`turn-<turn id>`, `event-<id>`, `ubume-intro`) prefix every row key and cache
//! key downstream, so they must stay the same across renders. Everything here is pure.

use std::collections::HashMap;

use ubume_core::codex::codex_auth::{CodexAuthState, get_auth_state_label};
use ubume_core::config::settings::{APP_VERSION, StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::Env;
use ubume_core::session::types::{RunStatus, TimelineEvent, UiState};
use ubume_core::version::channel::format_ubume_version_label;
use ubume_json::Tri;

use super::measure::cards::{TurnRenderItem, TurnRenderState, TurnTimelineItem};
use super::measure::event_rows::{EventRenderTimelineItem, StandaloneTimelineEvent};
use super::measure::stable_snapshot::RenderTimelineItem;
use super::measure::startup_branding_rows::{IntroDetails, IntroRenderTimelineItem};
use super::turn_group::{TurnOpacity, resolve_turn_run_phase};
use crate::layout::{Layout, StartupHeaderMode};
use crate::render::responsive_header::ResponsiveHeader;
use crate::render::startup_logo_layout::StartupLogoSize;

/// The key of the startup header item.
pub const INTRO_ITEM_KEY: &str = "ubume-intro";

/// One entry of the grouped transcript: a turn or a standalone event.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineItem {
    /// The prompt, run and reply sharing one turn id.
    Turn(Box<TurnTimelineItem>),
    /// A system notice, an error or a shell command.
    Event(StandaloneTimelineEvent),
}

/// Whether `event` stands alone, outside any turn: a system notice, an error or a shell
/// command.
pub fn is_standalone_event(event: &TimelineEvent) -> bool {
    matches!(
        event,
        TimelineEvent::System(_) | TimelineEvent::Error(_) | TimelineEvent::Shell(_)
    )
}

/// The turn the UI state is about (thinking, responding, answer visible, awaiting the user,
/// or failed), if any.
pub fn get_active_turn_id(ui_state: &UiState) -> Option<i64> {
    match ui_state {
        UiState::Thinking { turn_id }
        | UiState::Responding { turn_id }
        | UiState::AnswerVisible { turn_id }
        | UiState::AwaitingUserAction { turn_id, .. }
        | UiState::Error { turn_id, .. } => Some(*turn_id),
        UiState::Idle | UiState::ShellRunning { .. } => None,
    }
}

/// Whether the UI state is one where work is in flight.
pub fn is_busy_ui_state(ui_state: &UiState) -> bool {
    ui_state.is_busy()
}

/// The turn ids of the runs that are still running, in event order.
pub fn get_running_turn_ids(events: &[TimelineEvent]) -> Vec<i64> {
    events
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::Run(run) if run.status == RunStatus::Running => Some(run.turn_id),
            _ => None,
        })
        .collect()
}

/// A place in the grouped output while it is being built.
enum Slot {
    Event(StandaloneTimelineEvent),
    Turn(usize),
}

/// Groups `events` into turn items (in order of first appearance) and standalone items.
/// Turns with neither a prompt nor a reply are dropped, but the turn numbering counts every
/// turn seen, dropped ones included.
pub fn build_timeline_items(events: &[TimelineEvent]) -> Vec<TimelineItem> {
    let mut slots: Vec<Slot> = Vec::new();
    let mut turns: Vec<TurnTimelineItem> = Vec::new();
    let mut turn_by_id: HashMap<i64, usize> = HashMap::new();

    for event in events {
        let turn_id = match event {
            TimelineEvent::System(event) => {
                slots.push(Slot::Event(StandaloneTimelineEvent::System(event.clone())));
                continue;
            }
            TimelineEvent::Error(event) => {
                slots.push(Slot::Event(StandaloneTimelineEvent::Error(event.clone())));
                continue;
            }
            TimelineEvent::Shell(event) => {
                slots.push(Slot::Event(StandaloneTimelineEvent::Shell(event.clone())));
                continue;
            }
            TimelineEvent::User(event) => event.turn_id,
            TimelineEvent::Run(event) => event.turn_id,
            TimelineEvent::Assistant(event) => event.turn_id,
        };

        let turn_position = match turn_by_id.get(&turn_id) {
            Some(position) => *position,
            None => {
                turns.push(TurnTimelineItem {
                    turn_id,
                    turn_index: turns.len() + 1,
                    user: None,
                    run: None,
                    assistant: None,
                });
                let position = turns.len() - 1;
                turn_by_id.insert(turn_id, position);
                slots.push(Slot::Turn(position));
                position
            }
        };
        let turn = &mut turns[turn_position];
        match event {
            TimelineEvent::User(event) => turn.user = Some(event.clone()),
            TimelineEvent::Run(event) => turn.run = Some((**event).clone()),
            TimelineEvent::Assistant(event) => turn.assistant = Some(event.clone()),
            _ => {}
        }
    }

    slots
        .into_iter()
        .filter_map(|slot| match slot {
            Slot::Event(event) => Some(TimelineItem::Event(event)),
            Slot::Turn(position) => {
                let turn = &turns[position];
                (turn.user.is_some() || turn.assistant.is_some())
                    .then(|| TimelineItem::Turn(Box::new(turn.clone())))
            }
        })
        .collect()
}

/// Resolves the opacity of turns against a fixed list of turn ids. Built once per render
/// pass, so resolving every turn is linear in the number of turns.
#[derive(Debug, Clone)]
pub struct TurnOpacityResolver {
    index_by_id: HashMap<i64, i64>,
    last_turn_id: Option<i64>,
}

/// Builds a [`TurnOpacityResolver`] for `turn_ids`. A turn id listed twice resolves to its
/// last position, and an id that is not listed resolves to position -1.
pub fn create_turn_opacity_resolver(turn_ids: &[i64]) -> TurnOpacityResolver {
    let mut index_by_id = HashMap::new();
    for (index, id) in turn_ids.iter().enumerate() {
        index_by_id.insert(*id, index as i64);
    }
    TurnOpacityResolver {
        index_by_id,
        last_turn_id: turn_ids.last().copied(),
    }
}

impl TurnOpacityResolver {
    /// The opacity of `turn_id`: active for the active turn, recent for the one before it (or
    /// for the last turn when nothing is active), dim otherwise.
    pub fn resolve(&self, turn_id: i64, active_turn_id: Option<i64>) -> TurnOpacity {
        if self.last_turn_id.is_none() {
            return TurnOpacity::Dim;
        }
        let Some(active_turn_id) = active_turn_id else {
            return if Some(turn_id) == self.last_turn_id {
                TurnOpacity::Recent
            } else {
                TurnOpacity::Dim
            };
        };
        let active_index = self.index_by_id.get(&active_turn_id).copied().unwrap_or(-1);
        let current_index = self.index_by_id.get(&turn_id).copied().unwrap_or(-1);
        if current_index == active_index {
            TurnOpacity::Active
        } else if current_index == active_index - 1 {
            TurnOpacity::Recent
        } else {
            TurnOpacity::Dim
        }
    }
}

/// The opacity of one turn among `turn_ids`: active for the active turn, recent for the one
/// before it (or the last turn when nothing is active), dim otherwise.
pub fn resolve_turn_opacity(
    turn_ids: &[i64],
    turn_id: i64,
    active_turn_id: Option<i64>,
) -> TurnOpacity {
    create_turn_opacity_resolver(turn_ids).resolve(turn_id, active_turn_id)
}

/// The id of a standalone event.
fn event_id(event: &StandaloneTimelineEvent) -> i64 {
    match event {
        StandaloneTimelineEvent::System(event) => event.id,
        StandaloneTimelineEvent::Error(event) => event.id,
        StandaloneTimelineEvent::Shell(event) => event.id,
    }
}

/// One turn as a render item against `ui_state`.
fn turn_render_item(
    turn: &TurnTimelineItem,
    resolver: &TurnOpacityResolver,
    active_turn_id: Option<i64>,
    question_turn_id: Option<i64>,
    question: Option<&str>,
    ui_state: &UiState,
) -> RenderTimelineItem {
    RenderTimelineItem::Turn(Box::new(TurnRenderItem {
        key: format!("turn-{}", turn.turn_id),
        padded: false,
        item: turn.clone(),
        render_state: TurnRenderState {
            opacity: resolver.resolve(turn.turn_id, active_turn_id),
            question: if question_turn_id == Some(turn.turn_id) {
                question.map(str::to_string)
            } else {
                None
            },
            run_phase: resolve_turn_run_phase(
                turn.run.as_ref(),
                turn.assistant.as_ref(),
                ui_state,
                turn.turn_id,
            ),
        },
    }))
}

/// Render items for finished (static) events. The run phase is resolved against an idle UI
/// state and no item is padded. `turn_ids` lists every turn, static and active, so opacity is
/// relative to the whole transcript.
pub fn build_static_render_items(
    items: &[TimelineItem],
    turn_ids: &[i64],
    active_turn_id: Option<i64>,
    question_turn_id: Option<i64>,
    question: Option<&str>,
) -> Vec<RenderTimelineItem> {
    let resolver = create_turn_opacity_resolver(turn_ids);
    items
        .iter()
        .map(|item| match item {
            TimelineItem::Event(event) => RenderTimelineItem::Event(EventRenderTimelineItem {
                key: format!("event-{}", event_id(event)),
                padded: false,
                event: event.clone(),
            }),
            TimelineItem::Turn(turn) => turn_render_item(
                turn,
                &resolver,
                active_turn_id,
                question_turn_id,
                question,
                &UiState::Idle,
            ),
        })
        .collect()
}

/// Render items for in-flight events, with the run phase, the opacity and the pending
/// question taken from the live UI state. Standalone events here are padded.
pub fn build_active_render_items(
    items: &[TimelineItem],
    turn_ids: &[i64],
    ui_state: &UiState,
) -> Vec<RenderTimelineItem> {
    let active_turn_id = get_active_turn_id(ui_state);
    let (question_turn_id, question) = match ui_state {
        UiState::AwaitingUserAction { turn_id, question } => {
            (Some(*turn_id), Some(question.as_str()))
        }
        _ => (None, None),
    };
    let resolver = create_turn_opacity_resolver(turn_ids);

    items
        .iter()
        .map(|item| match item {
            TimelineItem::Event(event) => RenderTimelineItem::Event(EventRenderTimelineItem {
                key: format!("event-{}", event_id(event)),
                padded: true,
                event: event.clone(),
            }),
            TimelineItem::Turn(turn) => turn_render_item(
                turn,
                &resolver,
                active_turn_id,
                question_turn_id,
                question,
                ui_state,
            ),
        })
        .collect()
}

/// The sign-in label with its first letter upper-cased.
pub fn format_auth_label(auth_state: CodexAuthState) -> String {
    let raw = get_auth_state_label(auth_state);
    let mut chars = raw.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What [`build_intro_render_item`] needs.
#[derive(Debug, Clone)]
pub struct IntroItemParams {
    /// The sign-in state.
    pub auth_state: CodexAuthState,
    /// The workspace label.
    pub workspace_label: String,
    /// The terminal layout.
    pub layout: Layout,
    /// The header size class, when one was chosen.
    pub startup_header_mode: Option<StartupHeaderMode>,
    /// The provider's display label.
    pub provider_label: Option<String>,
    /// Display label for the active model; absent when none is resolved.
    pub model_label: Option<String>,
    /// What the middle metadata line shows.
    pub middle_line: Option<StartupHeaderMiddleLine>,
    /// The model label as the startup header shows it.
    pub startup_model_label: Tri<String>,
    /// The usage line.
    pub usage_label: Tri<String>,
    /// Tilde-shortened workspace path used by the compact logo styles.
    pub workspace_path: Option<String>,
    /// The branding presentation; the classic banner when absent.
    pub logo_style: Option<StartupLogoStyle>,
    /// Responsive compact mark size.
    pub logo_size: Tri<StartupLogoSize>,
    /// The resolved header allocation.
    pub header_layout: Option<ResponsiveHeader>,
}

/// The startup header item: the logo, the version, the workspace and the provider or sign-in
/// line. Padded, and keyed `ubume-intro`. `env` decides whether the version carries the
/// development-channel mark.
pub fn build_intro_render_item(params: IntroItemParams, env: &Env) -> IntroRenderTimelineItem {
    IntroRenderTimelineItem {
        key: INTRO_ITEM_KEY.to_string(),
        padded: true,
        intro: IntroDetails {
            version: format_ubume_version_label(APP_VERSION, env),
            layout_mode: params.layout.mode,
            startup_header_mode: params.startup_header_mode,
            auth_label: format_auth_label(params.auth_state),
            workspace_label: params.workspace_label,
            provider_label: params.provider_label.map_or(Tri::Null, Tri::Value),
            model_label: params.model_label.map_or(Tri::Null, Tri::Value),
            middle_line: params.middle_line,
            startup_model_label: params.startup_model_label,
            usage_label: params.usage_label,
            workspace_path: params.workspace_path.map_or(Tri::Null, Tri::Value),
            logo_style: Some(params.logo_style.unwrap_or(StartupLogoStyle::Normal)),
            logo_size: params.logo_size,
            header_layout: params.header_layout,
        },
    }
}
