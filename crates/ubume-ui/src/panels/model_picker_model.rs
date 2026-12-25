//! The pure half of the model picker: model identity and display names, the grouping of
//! per-effort model variants, reasoning normalisation, the draft-selection reducer and the
//! responsive window.
//!
//! [`super::model_picker_screen`] draws the picker and handles its keys; everything here is
//! deterministic, so the selection rules (in particular the recovery when the model list
//! changes under an open picker) are tested on their own.
//!
//! Terms:
//! - *variant*: some providers (Antigravity) offer one model id per effort level
//!   (`gemini-3-pro-low`, `…-high`). The picker folds them into one row whose reasoning
//!   control chooses the variant; `raw.variantIds` keeps the original ids.
//! - *draft*: the highlighted row and reasoning level, which become the active route only when
//!   the user presses Enter.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use ubume_core::config::settings::format_reasoning_label;
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, ModelCapabilityStatus, ReasoningEffortCapability,
    normalize_reasoning_for_model_capabilities,
};
use ubume_core::models::reasoning_control::{
    BudgetStep, reconcile_reasoning, step_reasoning_budget,
};
use ubume_core::provider_runtime::types::{ReasoningControl, ReasoningTransport};
use ubume_json::{Object, Value};

use super::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};

// ─── Identity and display ────────────────────────────────────────────────────────────────

/// `raw.variantIds`, else `raw.raw.variantIds`, as `??` picks between them.
fn variant_id_value(raw: &Object) -> Option<&Value> {
    match raw.get("variantIds") {
        Some(value) if !value.is_null() => Some(value),
        _ => raw
            .get("raw")
            .and_then(Value::as_object)
            .and_then(|inner| inner.get("variantIds")),
    }
}

/// The original per-effort model ids folded into a grouped variant row (empty for any other
/// row). Entries that are not strings are skipped.
pub fn get_variant_model_ids(model: &CodexModelCapability) -> Vec<String> {
    let Some(raw) = model.raw.as_object() else {
        return Vec::new();
    };
    match variant_id_value(raw) {
        Some(Value::Array(ids)) => ids
            .iter()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether `model_id` names this row: its model id, its catalog id or one of its variants.
pub fn is_model_identified_by(model: &CodexModelCapability, model_id: &str) -> bool {
    model.model == model_id
        || model.id == model_id
        || get_variant_model_ids(model).iter().any(|id| id == model_id)
}

/// The row highlighted when the picker opens: the active model, else the first row.
pub fn get_initial_cursor(models: &[CodexModelCapability], current_model: &str) -> usize {
    models
        .iter()
        .position(|model| is_model_identified_by(model, current_model))
        .unwrap_or(0)
}

/// The suffix a Mistral Vibe execution class adds to a model name, in full or short form.
fn mistral_execution_suffix(model: &CodexModelCapability, compact: bool) -> &'static str {
    let class = model
        .raw
        .as_object()
        .and_then(|raw| raw.get("mistralExecutionClass"))
        .and_then(Value::as_str);
    let (full, short) = match class {
        Some("native-vibe") => (" · Native Vibe", " · Vibe"),
        Some("custom-vibe") => (" · Custom via Vibe (request unverified)", " · Custom"),
        Some("local-vibe") => (" · Local via Vibe", " · Local"),
        Some("unsupported") => (" · Unsupported", " · Unsupported"),
        _ => return "",
    };
    if compact { short } else { full }
}

/// The full row label, used for the highlighted row and the "Current:" line.
pub fn get_model_name(model: &CodexModelCapability) -> String {
    format!("{}{}", model.label, mistral_execution_suffix(model, false))
}

/// The shorter label of the other rows; the model id stands in for a missing label.
pub fn get_compact_model_name(model: &CodexModelCapability) -> String {
    let name = if model.label.is_empty() {
        &model.model
    } else {
        &model.label
    };
    format!("{name}{}", mistral_execution_suffix(model, true))
}

/// The discrete reasoning levels a model offers (empty when none or unknown).
pub fn get_reasoning_levels(model: Option<&CodexModelCapability>) -> &[ReasoningEffortCapability] {
    model
        .and_then(|model| model.supported_reasoning_levels.as_deref())
        .unwrap_or_default()
}

/// Where a Claude Code model list came from (the installed package, the command, the cache,
/// the settings or the fallback aliases), as a line for the picker. `None` for every other
/// provider and for an empty list.
pub fn get_model_source_marker(
    models: &[CodexModelCapability],
    active_provider_label: &str,
) -> Option<String> {
    if active_provider_label != "Claude" {
        return None;
    }
    let raw = models.first()?.raw.as_object();
    let source = raw
        .and_then(|raw| raw.get("source"))
        .and_then(Value::as_str);
    let source_label = match source {
        Some("claude-code-package") => "installed package metadata",
        Some("claude-code-command") => "Claude Code command",
        Some("claude-code-cache") => "Claude Code cache",
        Some("claude-code-config" | "settings" | "config") => "Claude settings",
        _ => "Claude Code",
    };
    match source {
        Some(
            "claude-code-package"
            | "claude-code-command"
            | "claude-code-cache"
            | "claude-code-config"
            | "claude-code"
            | "discovered",
        ) => {
            let aliases = raw
                .and_then(|raw| raw.get("discoveryKind"))
                .and_then(Value::as_str)
                == Some("aliases");
            Some(if aliases {
                format!("Claude Code aliases resolved from {source_label}")
            } else {
                format!("Claude Code models discovered from {source_label}")
            })
        }
        Some("settings" | "config") => {
            Some("Claude Code models discovered from Claude settings".to_string())
        }
        Some("fallback") => {
            Some("Claude Code discovery failed; using fallback aliases".to_string())
        }
        _ => None,
    }
}

// ─── Effort variants ─────────────────────────────────────────────────────────────────────

/// The effort levels a variant id may end with, in their canonical order.
const EFFORT_ORDER: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The effort a string ends with as `-<effort>` (ASCII letters in any case), with the text
/// before the dash.
fn effort_suffix(text: &str) -> Option<(&str, &'static str)> {
    EFFORT_ORDER.iter().find_map(|level| {
        let start = text.len().checked_sub(level.len() + 1)?;
        let tail = text.get(start..)?;
        (tail.starts_with('-') && tail[1..].eq_ignore_ascii_case(level))
            .then(|| (&text[..start], *level))
    })
}

/// Whether `character` ends a line for a regular expression's `.`.
fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// The family and effort of a per-effort model id: the whole id must be `<family>-<effort>`
/// with no line break in the family.
fn effort_variant(model_id: &str) -> Option<(&str, &'static str)> {
    effort_suffix(model_id).filter(|(family, _)| !family.chars().any(is_line_terminator))
}

/// A label without a trailing effort in parentheses (`Gemini 3 Pro (high)` becomes
/// `Gemini 3 Pro`), with the whitespace around it.
fn strip_effort_label(label: &str) -> &str {
    let trimmed = ubume_text::js::trim_end(label);
    let Some(inner) = trimmed.strip_suffix(')') else {
        return label;
    };
    let before = EFFORT_ORDER.iter().find_map(|level| {
        let start = inner.len().checked_sub(level.len())?;
        let tail = inner.get(start..)?;
        if !tail.eq_ignore_ascii_case(level) {
            return None;
        }
        inner[..start].strip_suffix('(')
    });
    match before {
        Some(before) => ubume_text::js::trim_end(before),
        None => label,
    }
}

fn effort_level(id: &str) -> ReasoningEffortCapability {
    ReasoningEffortCapability {
        id: id.to_string(),
        label: format_reasoning_label(id),
        description: None,
    }
}

/// `{ ...raw, variantIds: ids }`: an object record keeps its fields, an array becomes one
/// field per index, anything else is dropped.
fn with_variant_ids(raw: &Value, ids: &[String]) -> Value {
    let mut record = match raw {
        Value::Object(record) => record.clone(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item.clone()))
            .collect(),
        _ => Object::new(),
    };
    record.insert(
        "variantIds".to_string(),
        Value::Array(ids.iter().cloned().map(Value::String).collect()),
    );
    Value::Object(record)
}

fn is_variant_transport(model: &CodexModelCapability) -> bool {
    matches!(
        model.reasoning_control,
        Some(ReasoningControl::Levels {
            transport: ReasoningTransport::Variant,
            ..
        })
    )
}

/// The family and effort of a row that is one per-effort variant.
fn variant_row(model: &CodexModelCapability) -> Option<(&str, &'static str)> {
    if is_variant_transport(model) {
        effort_variant(&model.model)
    } else {
        None
    }
}

/// Folds per-effort model ids (`<family>-<effort>` with a `variant` reasoning transport) into
/// one row per family whose reasoning levels are the efforts present, in canonical order.
/// Every other model passes through. Rows keep the order in which each family (or model id)
/// first appears; a row whose id equals a family absorbs that family's variants.
pub fn collapse_gemini_effort_variants(
    models: &[CodexModelCapability],
) -> Vec<CodexModelCapability> {
    // Every grouped record ends up listing all of its family's ids, so the lists are
    // gathered first.
    let mut variant_ids: HashMap<&str, Vec<String>> = HashMap::new();
    for model in models {
        if let Some((family, _)) = variant_row(model) {
            variant_ids
                .entry(family)
                .or_default()
                .push(model.model.clone());
        }
    }

    let mut groups: IndexMap<String, CodexModelCapability> = IndexMap::new();
    let mut variant_levels: HashMap<&str, HashSet<&'static str>> = HashMap::new();
    for model in models {
        let Some((family, level)) = variant_row(model) else {
            groups.insert(model.id.clone(), model.clone());
            continue;
        };
        let ids = variant_ids
            .get(family)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let levels = variant_levels.entry(family).or_default();
        levels.insert(level);
        let Some(existing) = groups.get(family) else {
            let label = strip_effort_label(&model.label).to_string();
            let grouped = CodexModelCapability {
                id: family.to_string(),
                model: family.to_string(),
                description: Some(format!("Select the intelligence level for {label}.")),
                label,
                default_reasoning_level: Some(level.to_string()),
                supported_reasoning_levels: Some(vec![effort_level(level)]),
                reasoning_level_count: Some(1),
                reasoning_control: Some(ReasoningControl::Levels {
                    levels: vec![effort_level(level)],
                    r#default: level.to_string(),
                    transport: ReasoningTransport::Variant,
                }),
                raw: with_variant_ids(&model.raw, ids),
                ..model.clone()
            };
            groups.insert(family.to_string(), grouped);
            continue;
        };
        let ordered: Vec<&str> = EFFORT_ORDER
            .iter()
            .copied()
            .filter(|id| levels.contains(id))
            .collect();
        let r#default = existing
            .default_reasoning_level
            .clone()
            .unwrap_or_else(|| ordered[0].to_string());
        let merged = CodexModelCapability {
            supported_reasoning_levels: Some(ordered.iter().map(|id| effort_level(id)).collect()),
            reasoning_level_count: Some(ordered.len() as u64),
            reasoning_control: Some(ReasoningControl::Levels {
                levels: ordered.iter().map(|id| effort_level(id)).collect(),
                r#default,
                transport: ReasoningTransport::Variant,
            }),
            raw: with_variant_ids(&existing.raw, ids),
            ..existing.clone()
        };
        groups.insert(family.to_string(), merged);
    }

    groups
        .into_values()
        .map(|model| match variant_ids.get(model.model.as_str()) {
            Some(ids) => CodexModelCapability {
                raw: with_variant_ids(&model.raw, ids),
                ..model
            },
            None => model,
        })
        .collect()
}

/// The effort encoded in `model_id` when it is one of this row's variants.
pub fn get_variant_reasoning(
    model: Option<&CodexModelCapability>,
    model_id: &str,
) -> Option<String> {
    let model = model.filter(|model| is_variant_transport(model))?;
    if !get_variant_model_ids(model).iter().any(|id| id == model_id) {
        return None;
    }
    effort_suffix(model_id).map(|(_, level)| level.to_string())
}

/// The model id to activate for a row and a reasoning choice: the matching per-effort
/// variant for a variant row; otherwise the row's model (or the current id when it is one
/// of the row's variants).
pub fn resolve_variant_model_id(
    model: &CodexModelCapability,
    reasoning: &str,
    current_model: &str,
) -> String {
    let variant_ids = get_variant_model_ids(model);
    if !is_variant_transport(model) {
        return if variant_ids.iter().any(|id| id == current_model) {
            current_model.to_string()
        } else {
            model.model.clone()
        };
    }
    let suffix = format!("-{}", reasoning.to_lowercase());
    variant_ids
        .into_iter()
        .find(|id| id.ends_with(&suffix))
        .unwrap_or_else(|| model.model.clone())
}

// ─── Reasoning ───────────────────────────────────────────────────────────────────────────

/// Brings a reasoning value inside what the model supports: through its advertised
/// reasoning control when it has one, else by the Codex capability rules.
pub fn normalize_draft_reasoning(model: Option<&CodexModelCapability>, reasoning: &str) -> String {
    let Some(model) = model else {
        return reasoning.to_string();
    };
    if let Some(control) = &model.reasoning_control {
        return reconcile_reasoning(Some(control), reasoning);
    }
    let capabilities = CodexModelCapabilities {
        status: ModelCapabilityStatus::Ready,
        source: model.source,
        models: vec![model.clone()],
        discovered_at: 0.0,
        executable: None,
        error: None,
    };
    normalize_reasoning_for_model_capabilities(&model.model, reasoning, Some(&capabilities))
}

fn reasoning_index(levels: &[ReasoningEffortCapability], reasoning: &str) -> usize {
    levels
        .iter()
        .position(|level| level.id == reasoning)
        .unwrap_or(0)
}

// ─── Draft selection reducer ─────────────────────────────────────────────────────────────

/// The picker's draft. `identity` is the model id of the highlighted row, so the highlight
/// can follow that model when the list is reordered or refreshed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPickerSelection {
    /// The highlighted row.
    pub cursor: usize,
    /// The highlighted row's model id; `None` when the list was empty.
    pub identity: Option<String>,
    /// The drafted reasoning value.
    pub reasoning: String,
    /// For Claude models: the reasoning the user asked for, kept while a stale capability
    /// list cannot offer it, until fresh discovery arrives.
    pub requested_reasoning: Option<String>,
}

/// A step up or down a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerStep {
    /// One row up, or the lower reasoning level.
    Previous,
    /// One row down, or the higher reasoning level.
    Next,
}

impl PickerStep {
    fn delta(self) -> i64 {
        match self {
            PickerStep::Previous => -1,
            PickerStep::Next => 1,
        }
    }

    fn budget(self) -> BudgetStep {
        match self {
            PickerStep::Previous => BudgetStep::Down,
            PickerStep::Next => BudgetStep::Up,
        }
    }
}

/// A change to the draft.
#[derive(Debug, Clone, Copy)]
pub enum ModelPickerSelectionAction<'a> {
    /// Move the highlight by one row (held inside the list).
    Move {
        /// The rows.
        models: &'a [CodexModelCapability],
        /// Which way.
        direction: PickerStep,
    },
    /// Move the highlight to a row (held inside the list).
    Select {
        /// The rows.
        models: &'a [CodexModelCapability],
        /// The wanted row; may lie outside the list.
        index: i64,
    },
    /// Step the reasoning level or budget of the highlighted model.
    StepReasoning {
        /// The rows.
        models: &'a [CodexModelCapability],
        /// Which way.
        direction: PickerStep,
    },
    /// Set the reasoning value directly (the budget's `auto` and `budget:0` shortcuts).
    SetReasoning {
        /// The new value.
        reasoning: &'a str,
    },
    /// The model list or the active route changed while the picker is open.
    /// `active_changed` says the active model or reasoning changed, in which case the draft
    /// reasoning is taken from the active route again.
    Sync {
        /// The new rows.
        models: &'a [CodexModelCapability],
        /// The active model.
        current_model: &'a str,
        /// The active reasoning.
        current_reasoning: &'a str,
        /// Whether the active route changed.
        active_changed: bool,
    },
}

/// Whether a model's raw record says it is a Claude model, which keeps the requested
/// reasoning beside the draft.
fn is_claude_model(model: Option<&CodexModelCapability>) -> bool {
    let Some(raw) = model.and_then(|model| model.raw.as_object()) else {
        return false;
    };
    raw.get("providerId").and_then(Value::as_str) == Some("anthropic")
        || raw.contains_key("effortSource")
        || raw
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|source| source.starts_with("claude-code"))
}

/// The draft when the picker opens: the active model highlighted, with its reasoning (the
/// effort of the active variant for a variant row).
pub fn init_model_picker_selection(
    models: &[CodexModelCapability],
    current_model: &str,
    current_reasoning: &str,
) -> ModelPickerSelection {
    let cursor = get_initial_cursor(models, current_model);
    let model = models.get(cursor);
    let requested = get_variant_reasoning(model, current_model)
        .unwrap_or_else(|| current_reasoning.to_string());
    ModelPickerSelection {
        cursor,
        identity: model.map(|model| model.model.clone()),
        reasoning: normalize_draft_reasoning(model, &requested),
        requested_reasoning: is_claude_model(model).then(|| current_reasoning.to_string()),
    }
}

/// Highlights `index` (held inside the list); the new row's preferred reasoning wins when it
/// has one.
fn highlight(
    state: &ModelPickerSelection,
    models: &[CodexModelCapability],
    index: i64,
) -> ModelPickerSelection {
    let cursor = (models.len() as i64 - 1).min(index).max(0) as usize;
    let model = models.get(cursor);
    let claude = is_claude_model(model);
    let requested = match model.and_then(|model| model.reasoning_preference.clone()) {
        Some(preference) => preference,
        None if claude => state
            .requested_reasoning
            .clone()
            .unwrap_or_else(|| state.reasoning.clone()),
        None => state.reasoning.clone(),
    };
    ModelPickerSelection {
        cursor,
        identity: model.map(|model| model.model.clone()),
        reasoning: normalize_draft_reasoning(model, &requested),
        requested_reasoning: claude.then_some(requested),
    }
}

/// The draft after `action`.
///
/// When the list changes (`Sync`), the highlight stays on the same model (by id or variant
/// id) if it is still listed; otherwise it keeps its row, held inside the new list. An empty
/// list parks the cursor at 0 and takes the draft reasoning from the active route; Enter
/// then closes the picker (`EmptySelection`) instead of choosing a model that is gone.
pub fn model_picker_selection_reducer(
    state: &ModelPickerSelection,
    action: ModelPickerSelectionAction<'_>,
) -> ModelPickerSelection {
    match action {
        ModelPickerSelectionAction::Move { models, direction } => {
            highlight(state, models, state.cursor as i64 + direction.delta())
        }
        ModelPickerSelectionAction::Select { models, index } => highlight(state, models, index),
        ModelPickerSelectionAction::SetReasoning { reasoning } => ModelPickerSelection {
            reasoning: reasoning.to_string(),
            requested_reasoning: state
                .requested_reasoning
                .as_ref()
                .map(|_| reasoning.to_string()),
            ..state.clone()
        },
        ModelPickerSelectionAction::StepReasoning { models, direction } => {
            let model = models.get(state.cursor);
            if let Some(control @ ReasoningControl::Budget { .. }) =
                model.and_then(|model| model.reasoning_control.as_ref())
            {
                return ModelPickerSelection {
                    reasoning: step_reasoning_budget(control, &state.reasoning, direction.budget())
                        .unwrap_or_else(|| state.reasoning.clone()),
                    ..state.clone()
                };
            }
            let levels = get_reasoning_levels(model);
            if levels.len() <= 1 {
                return state.clone();
            }
            let current = reasoning_index(levels, &state.reasoning) as i64;
            let next = (levels.len() as i64 - 1)
                .min(current + direction.delta())
                .max(0) as usize;
            let reasoning = levels[next].id.clone();
            let requested_reasoning = if is_claude_model(model) {
                Some(reasoning.clone())
            } else {
                state.requested_reasoning.clone()
            };
            ModelPickerSelection {
                reasoning,
                requested_reasoning,
                ..state.clone()
            }
        }
        ModelPickerSelectionAction::Sync {
            models,
            current_model,
            current_reasoning,
            active_changed,
        } => {
            if models.is_empty() {
                return ModelPickerSelection {
                    cursor: 0,
                    reasoning: current_reasoning.to_string(),
                    ..state.clone()
                };
            }
            let identity = state.identity.as_deref().unwrap_or_default();
            let identity_index = models.iter().position(|model| {
                state.identity.as_deref() == Some(model.model.as_str())
                    || get_variant_model_ids(model).iter().any(|id| id == identity)
            });
            let cursor = identity_index.unwrap_or_else(|| state.cursor.min(models.len() - 1));
            let model = models.get(cursor);
            let claude = is_claude_model(model);
            let requested = if active_changed {
                get_variant_reasoning(model, current_model)
                    .unwrap_or_else(|| current_reasoning.to_string())
            } else if claude {
                state
                    .requested_reasoning
                    .clone()
                    .unwrap_or_else(|| state.reasoning.clone())
            } else {
                state.reasoning.clone()
            };
            ModelPickerSelection {
                cursor,
                identity: model.map(|model| model.model.clone()),
                reasoning: normalize_draft_reasoning(model, &requested),
                requested_reasoning: claude.then_some(requested),
            }
        }
    }
}

// ─── Responsive window ───────────────────────────────────────────────────────────────────

/// How much of the picker fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPickerWindowMode {
    /// Everything fits.
    Full,
    /// Every model row and some of the chrome.
    Compact,
    /// A scrolling list.
    Windowed,
}

impl ModelPickerWindowMode {
    /// The mode's name: `full`, `compact` or `windowed`.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelPickerWindowMode::Full => "full",
            ModelPickerWindowMode::Compact => "compact",
            ModelPickerWindowMode::Windowed => "windowed",
        }
    }
}

/// Which chrome rows fit, and the visible part of the model list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPickerWindow {
    /// The first visible row; keep it as the next scroll offset.
    pub start: usize,
    /// One past the last visible row.
    pub end: usize,
    /// How many rows fit.
    pub capacity: usize,
    /// The highlighted row, held inside the list.
    pub selected_index: usize,
    /// Whether the list is longer than the window.
    pub has_overflow: bool,
    /// Rows above the window.
    pub hidden_above: usize,
    /// Rows below the window.
    pub hidden_below: usize,
    /// How much fits.
    pub mode: ModelPickerWindowMode,
    /// Show a "Current: …" line because the active model is scrolled out of view.
    pub show_current_line: bool,
    /// Show the "Choose a … model" line.
    pub show_route_text: bool,
    /// Show the reasoning line.
    pub show_reasoning_text: bool,
    /// Show where the model list came from.
    pub show_source_marker: bool,
}

/// What the window is computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPickerWindowParams {
    /// The number of rows.
    pub item_count: usize,
    /// The highlighted row.
    pub selected_index: i64,
    /// The rows of the panel body inside the border.
    pub available_rows: i64,
    /// The previous window start.
    pub scroll_offset: i64,
    /// Whether there is a source line to show.
    pub has_source_marker: bool,
    /// False when the app's layout hides panel column headers; rules out the full layout.
    pub allow_full: bool,
    /// The active model's row, or -1.
    pub active_model_index: i64,
}

/// What the window shows besides the list.
struct Chrome {
    mode: ModelPickerWindowMode,
    show_current_line: bool,
    show_route_text: bool,
    show_reasoning_text: bool,
    show_source_marker: bool,
}

fn window_from(viewport: PickerViewport, chrome: Chrome) -> ModelPickerWindow {
    ModelPickerWindow {
        start: viewport.start,
        end: viewport.end,
        capacity: viewport.capacity,
        selected_index: viewport.selected_index,
        has_overflow: viewport.has_overflow,
        hidden_above: viewport.hidden_above,
        hidden_below: viewport.hidden_below,
        mode: chrome.mode,
        show_current_line: chrome.show_current_line,
        show_route_text: chrome.show_route_text,
        show_reasoning_text: chrome.show_reasoning_text,
        show_source_marker: chrome.show_source_marker,
    }
}

/// Chooses the richest layout that fits `available_rows`, dropping chrome in this order: the
/// source line, the route line, the reasoning line; and finally scrolling the list (with a
/// "Current:" line when the active model is outside the visible window).
pub fn calculate_model_picker_window(params: ModelPickerWindowParams) -> ModelPickerWindow {
    let ModelPickerWindowParams {
        item_count,
        selected_index,
        available_rows,
        scroll_offset,
        has_source_marker,
        allow_full,
        active_model_index,
    } = params;
    let viewport = |chrome_rows: i64| {
        calculate_responsive_picker_viewport(PickerViewportOptions {
            item_count: item_count as f64,
            selected_index: selected_index as f64,
            available_rows: available_rows as f64,
            chrome_rows: chrome_rows as f64,
            scroll_offset: Some(scroll_offset as f64),
        })
    };
    let items = item_count as i64;
    let full_chrome = 5 + i64::from(has_source_marker);
    let listed = |mode, show_route_text, show_reasoning_text, show_source_marker| Chrome {
        mode,
        show_current_line: false,
        show_route_text,
        show_reasoning_text,
        show_source_marker,
    };
    if allow_full && items + full_chrome <= available_rows {
        return window_from(
            viewport(full_chrome),
            listed(ModelPickerWindowMode::Full, true, true, has_source_marker),
        );
    }
    if allow_full && items + 5 <= available_rows {
        return window_from(
            viewport(3),
            listed(ModelPickerWindowMode::Full, true, true, false),
        );
    }
    if items + 4 <= available_rows {
        return window_from(
            viewport(2),
            listed(ModelPickerWindowMode::Compact, false, true, false),
        );
    }
    if items + 2 <= available_rows {
        return window_from(
            viewport(1),
            listed(ModelPickerWindowMode::Compact, false, false, false),
        );
    }

    // Windowed: a second chrome row is kept for "Current:" only when the active model would
    // otherwise be scrolled out of view, then checked again with the smaller window.
    let outside = |window: &PickerViewport| {
        active_model_index < window.start as i64 || active_model_index >= window.end as i64
    };
    let mut window = viewport(1);
    let mut show_current_line = active_model_index >= 0 && outside(&window);
    if show_current_line {
        window = viewport(2);
        show_current_line = outside(&window);
    }
    window_from(
        window,
        Chrome {
            mode: ModelPickerWindowMode::Windowed,
            show_current_line,
            show_route_text: false,
            show_reasoning_text: false,
            show_source_marker: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::models::codex_model_capabilities::ModelCapabilitySource;
    use ubume_json::json;

    fn levels(ids: &[&str]) -> Vec<ReasoningEffortCapability> {
        ids.iter()
            .map(|id| ReasoningEffortCapability {
                id: (*id).to_string(),
                label: (*id).to_string(),
                description: None,
            })
            .collect()
    }

    fn model(id: &str) -> CodexModelCapability {
        CodexModelCapability {
            id: id.to_string(),
            model: id.to_string(),
            label: id.to_string(),
            description: None,
            available: true,
            hidden: false,
            is_default: false,
            default_reasoning_level: None,
            supported_reasoning_levels: None,
            reasoning_level_count: None,
            reasoning_control: None,
            reasoning_preference: None,
            source: ModelCapabilitySource::Fallback,
            raw: Value::Null,
        }
    }

    fn with_levels(id: &str, ids: &[&str], preference: Option<&str>) -> CodexModelCapability {
        CodexModelCapability {
            supported_reasoning_levels: Some(levels(ids)),
            reasoning_control: Some(ReasoningControl::Levels {
                levels: levels(ids),
                r#default: ids[0].to_string(),
                transport: ReasoningTransport::Parameter,
            }),
            reasoning_preference: preference.map(str::to_string),
            ..model(id)
        }
    }

    fn budget() -> CodexModelCapability {
        CodexModelCapability {
            reasoning_control: Some(ReasoningControl::Budget {
                min: 1024,
                max: 4096,
                r#default: 2048,
                auto: true,
                can_disable: true,
            }),
            ..model("budget")
        }
    }

    fn variant(level: &str) -> CodexModelCapability {
        CodexModelCapability {
            label: format!("Gemini 3 Pro ({level})"),
            supported_reasoning_levels: Some(levels(&[level])),
            reasoning_control: Some(ReasoningControl::Levels {
                levels: levels(&[level]),
                r#default: level.to_string(),
                transport: ReasoningTransport::Variant,
            }),
            ..model(&format!("gemini-3-pro-{level}"))
        }
    }

    fn selection(cursor: usize, identity: &str, reasoning: &str) -> ModelPickerSelection {
        ModelPickerSelection {
            cursor,
            identity: Some(identity.to_string()),
            reasoning: reasoning.to_string(),
            requested_reasoning: None,
        }
    }

    fn abc() -> [CodexModelCapability; 3] {
        [
            with_levels("a", &["low", "medium", "high"], None),
            with_levels("b", &["low", "high"], Some("high")),
            with_levels("c", &["medium"], None),
        ]
    }

    #[test]
    fn the_initial_draft_highlights_the_active_model_with_a_supported_reasoning_level() {
        let models = abc();
        // An unsupported "medium" falls back to the control's default.
        assert_eq!(
            init_model_picker_selection(&models, "b", "medium"),
            selection(1, "b", "low")
        );
        assert_eq!(get_initial_cursor(&models[..2], "missing"), 0);
    }

    #[test]
    fn moving_clamps_at_the_ends_and_adopts_a_models_preferred_reasoning() {
        let models = abc();
        let mut state = selection(0, "a", "medium");
        state = model_picker_selection_reducer(
            &state,
            ModelPickerSelectionAction::Move {
                models: &models,
                direction: PickerStep::Previous,
            },
        );
        assert_eq!(state.cursor, 0);
        state = model_picker_selection_reducer(
            &state,
            ModelPickerSelectionAction::Move {
                models: &models,
                direction: PickerStep::Next,
            },
        );
        assert_eq!(state, selection(1, "b", "high"));
        state = model_picker_selection_reducer(
            &state,
            ModelPickerSelectionAction::Select {
                models: &models,
                index: 99,
            },
        );
        assert_eq!(state.cursor, 2);
    }

    #[test]
    fn reasoning_steps_through_discrete_levels_and_token_budgets() {
        let [a, _, c] = abc();
        let models = [a];
        let mut state = selection(0, "a", "low");
        for _ in 0..3 {
            state = model_picker_selection_reducer(
                &state,
                ModelPickerSelectionAction::StepReasoning {
                    models: &models,
                    direction: PickerStep::Next,
                },
            );
        }
        assert_eq!(state.reasoning, "high", "clamped at the last level");

        let single = selection(0, "c", "medium");
        let models = [c];
        assert_eq!(
            model_picker_selection_reducer(
                &single,
                ModelPickerSelectionAction::StepReasoning {
                    models: &models,
                    direction: PickerStep::Next,
                },
            ),
            single,
            "a single level cannot change"
        );

        let budgeted = selection(0, "budget", "budget:4096");
        let models = [budget()];
        let step = |direction| {
            model_picker_selection_reducer(
                &budgeted,
                ModelPickerSelectionAction::StepReasoning {
                    models: &models,
                    direction,
                },
            )
            .reasoning
        };
        assert_eq!(step(PickerStep::Next), "budget:4096");
        assert_eq!(step(PickerStep::Previous), "budget:3072");
    }

    #[test]
    fn sync_follows_the_highlighted_model_when_the_list_is_reordered() {
        let [a, b, c] = abc();
        let models = [c, a, b];
        let state = selection(1, "b", "high");
        assert_eq!(
            model_picker_selection_reducer(
                &state,
                ModelPickerSelectionAction::Sync {
                    models: &models,
                    current_model: "a",
                    current_reasoning: "low",
                    active_changed: false,
                },
            ),
            selection(2, "b", "high")
        );
    }

    #[test]
    fn sync_recovers_when_the_highlighted_model_disappears() {
        let [a, b, _] = abc();
        let models = [a, b];
        let state = selection(2, "c", "medium");
        assert_eq!(
            model_picker_selection_reducer(
                &state,
                ModelPickerSelectionAction::Sync {
                    models: &models,
                    current_model: "a",
                    current_reasoning: "low",
                    active_changed: false,
                },
            ),
            selection(1, "b", "low")
        );
    }

    #[test]
    fn sync_with_an_empty_list_parks_the_cursor_and_resets_the_draft_reasoning() {
        let state = selection(2, "c", "medium");
        assert_eq!(
            model_picker_selection_reducer(
                &state,
                ModelPickerSelectionAction::Sync {
                    models: &[],
                    current_model: "a",
                    current_reasoning: "xhigh",
                    active_changed: false,
                },
            ),
            selection(0, "c", "xhigh")
        );
    }

    #[test]
    fn sync_reseeds_reasoning_only_when_the_active_route_changed() {
        let [a, _, _] = abc();
        let models = [a];
        let state = selection(0, "a", "low");
        let sync = |active_changed| {
            model_picker_selection_reducer(
                &state,
                ModelPickerSelectionAction::Sync {
                    models: &models,
                    current_model: "a",
                    current_reasoning: "high",
                    active_changed,
                },
            )
            .reasoning
        };
        assert_eq!(sync(false), "low");
        assert_eq!(sync(true), "high");
    }

    #[test]
    fn gemini_effort_variants_collapse_into_one_row_that_resolves_back_to_a_variant_id() {
        let plain = model("gemini-flash");
        let collapsed =
            collapse_gemini_effort_variants(&[variant("high"), plain.clone(), variant("low")]);
        let ids: Vec<&str> = collapsed.iter().map(|row| row.model.as_str()).collect();
        assert_eq!(ids, ["gemini-3-pro", "gemini-flash"]);
        let family = &collapsed[0];
        assert_eq!(family.label, "Gemini 3 Pro");
        let level_ids: Vec<&str> = family
            .supported_reasoning_levels
            .iter()
            .flatten()
            .map(|level| level.id.as_str())
            .collect();
        assert_eq!(level_ids, ["low", "high"], "levels are in canonical order");
        assert!(is_model_identified_by(family, "gemini-3-pro-low"));
        assert_eq!(
            get_variant_reasoning(Some(family), "gemini-3-pro-high").as_deref(),
            Some("high")
        );
        assert_eq!(
            resolve_variant_model_id(family, "low", "gemini-3-pro-high"),
            "gemini-3-pro-low"
        );
        assert_eq!(
            resolve_variant_model_id(&plain, "high", "gemini-flash"),
            "gemini-flash"
        );
    }

    #[test]
    fn mistral_execution_classes_add_full_and_compact_suffixes() {
        let vibe = CodexModelCapability {
            label: "Devstral".to_string(),
            raw: json!({ "mistralExecutionClass": "native-vibe" }),
            ..model("devstral")
        };
        assert_eq!(get_model_name(&vibe), "Devstral · Native Vibe");
        assert_eq!(get_compact_model_name(&vibe), "Devstral · Vibe");
        let unlabeled = CodexModelCapability {
            label: String::new(),
            ..model("id-only")
        };
        assert_eq!(get_compact_model_name(&unlabeled), "id-only");
    }

    #[test]
    fn the_window_drops_chrome_before_scrolling_and_shows_the_active_model_when_it_scrolls_away() {
        let base = ModelPickerWindowParams {
            item_count: 4,
            selected_index: 0,
            available_rows: 10,
            scroll_offset: 0,
            has_source_marker: true,
            allow_full: true,
            active_model_index: 0,
        };
        let full = calculate_model_picker_window(base);
        assert_eq!(full.mode, ModelPickerWindowMode::Full);
        assert!(full.show_source_marker);

        let no_marker = calculate_model_picker_window(ModelPickerWindowParams {
            available_rows: 9,
            ..base
        });
        assert_eq!(no_marker.mode, ModelPickerWindowMode::Full);
        assert!(!no_marker.show_source_marker);

        let compact = calculate_model_picker_window(ModelPickerWindowParams {
            available_rows: 8,
            ..base
        });
        assert_eq!(
            (
                compact.mode,
                compact.show_route_text,
                compact.show_reasoning_text
            ),
            (ModelPickerWindowMode::Compact, false, true)
        );

        let windowed = calculate_model_picker_window(ModelPickerWindowParams {
            item_count: 20,
            available_rows: 6,
            selected_index: 15,
            active_model_index: 0,
            ..base
        });
        assert_eq!(windowed.mode, ModelPickerWindowMode::Windowed);
        assert!(windowed.show_current_line);
        assert_eq!(
            windowed.end - windowed.start,
            4,
            "one row is given up for the Current: line"
        );
    }

    #[test]
    fn effort_labels_and_ids_are_split_as_the_patterns_read_them() {
        assert_eq!(strip_effort_label("Gemini 3 Pro (high)"), "Gemini 3 Pro");
        assert_eq!(strip_effort_label("A (low) (HIGH)  "), "A (low)");
        assert_eq!(strip_effort_label("X(xhigh)"), "X");
        assert_eq!(strip_effort_label("D (xhigh"), "D (xhigh");
        assert_eq!(strip_effort_label("E ( low)"), "E ( low)");
        assert_eq!(effort_variant("a-b-LOW"), Some(("a-b", "low")));
        assert_eq!(effort_variant("a-xhigh"), Some(("a", "xhigh")));
        assert_eq!(effort_variant("fam\nline-low"), None);
        assert_eq!(effort_variant("ahigh"), None);
        assert_eq!(effort_suffix("fam\nline-low"), Some(("fam\nline", "low")));
    }
}
