//! Google's model list as the Antigravity CLI (`agy`) advertises it: `agy models` output
//! turned into models whose native selectors are kept exactly as printed, the selector a
//! saved model and reasoning pair runs with, display labels, legacy model ids, the reasoning
//! levels a model reports through its `/effort` command, and the permission mode a request
//! maps to.

use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::config::settings::Mode;
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::models::model_selection::resolve_catalog_model;
use crate::provider_runtime::types::{
    ModelDeployment, ProviderChatRequest, ProviderId, ProviderModel, ProviderModelSource,
    ReasoningControl, ReasoningTransport, RunIntent,
};

/// The model a new Google route starts with.
pub const ANTIGRAVITY_DEFAULT_MODEL_ID: &str = "gemini-3.5-flash";
/// The reasoning level a new Google route starts with.
pub const ANTIGRAVITY_DEFAULT_REASONING: &str = "high";
/// The Google provider's name for [`ANTIGRAVITY_DEFAULT_MODEL_ID`].
pub const GOOGLE_DEFAULT_MODEL_ID: &str = ANTIGRAVITY_DEFAULT_MODEL_ID;

/// JavaScript's `\s`, as the inside of a character class.
const SPACE: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
/// JavaScript's line terminators, which `.` does not match.
const LINE_END: &str = r"\n\r\x{2028}\x{2029}";

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

/// `word` matched with JavaScript's `i` flag: ASCII letters in either case, nothing else
/// folded.
fn ignoring_case(word: &str) -> String {
    word.chars()
        .map(|scalar| {
            if scalar.is_ascii_alphabetic() {
                format!(
                    "[{}{}]",
                    scalar.to_ascii_lowercase(),
                    scalar.to_ascii_uppercase()
                )
            } else {
                regex::escape(&scalar.to_string())
            }
        })
        .collect()
}

/// `^(\S+)(?:\t+| {2,})(.+)$`: a selector, then tabs or at least two spaces, then a label.
static TWO_COLUMNS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"\A([^{SPACE}]+)(?:\t+| {{2,}})([^{LINE_END}]+)\z"
    ))
});
/// `^(Gemini|Claude|GPT)[a-z0-9 .()_-]+$` under `i`: a display-only model row.
static LEGACY_NAME: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u)\A(?:Gemini|Claude|GPT)[a-z0-9 .()_-]+\z"));
/// `^(\S+)\s{2,}(.+)$`: a display-only row that still carries two columns.
static LEGACY_COLUMNS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"\A([^{SPACE}]+)[{SPACE}]{{2,}}([^{LINE_END}]+)\z"
    ))
});
/// `^(.*?)\s+\(([^()]+)\)$`: a label ending in a parenthesized variant.
static VARIANT_LABEL: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!(r"\A([^{LINE_END}]*?)[{SPACE}]+\(([^()]+)\)\z")));
/// `^(?:fetching|available models|model\s+|[-─═]+$)` under `i`: headers and rules.
static HEADER_ROW: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"\A(?:{}|{}|{}[{SPACE}]+|[-─═]+\z)",
        ignoring_case("fetching"),
        ignoring_case("available models"),
        ignoring_case("model"),
    ))
});
/// `^(?:gemini|claude|gpt|[a-z]+-)[a-z0-9 .()_-]+$` under `i`: a selector printed alone.
static BARE_SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u)\A(?:gemini|claude|gpt|[a-z]+-)[a-z0-9 .()_-]+\z"));
/// `-(low|medium|high|xhigh|max)$` under `i`: a reasoning variant at the end of a selector.
static VARIANT_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u)-(low|medium|high|xhigh|max)\z"));

/// The order reasoning levels are listed in; others follow in the order they came.
const REASONING_DISPLAY_ORDER: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `text.split(/\r?\n/)`.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len() - 1;
    for line in &mut lines[..last] {
        if let Some(stripped) = line.strip_suffix('\r') {
            *line = stripped;
        }
    }
    lines
}

/// A variant name as a label: each word capitalized, words split at `-`, `_` and spaces.
fn format_variant_label(value: &str) -> String {
    let words: Vec<String> = value
        .split(|scalar: char| scalar == '-' || scalar == '_' || js::is_whitespace(scalar))
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut scalars = part.chars();
            let Some(first) = scalars.next() else {
                return String::new();
            };
            let rest = scalars.as_str().to_lowercase();
            // JavaScript upper-cases the first UTF-16 unit; half a pair stays as it is.
            if first.len_utf16() == 1 {
                format!("{}{rest}", first.to_uppercase())
            } else {
                format!("{first}{rest}")
            }
        })
        .collect();
    let joined = words.join(" ");
    if joined.is_empty() {
        value.to_string()
    } else {
        joined
    }
}

/// A model id built from a selector or label: lower case, every run of characters other
/// than `a-z`, `0-9` and `.` replaced by one `-`, and no `-` at either end.
fn normalize_agy_id(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut in_run = false;
    for scalar in lower.chars() {
        if scalar.is_ascii_lowercase() || scalar.is_ascii_digit() || scalar == '.' {
            out.push(scalar);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The default level for a model offering `efforts`: `high` for the two Gemini families
/// that start there, otherwise the first one listed.
fn preferred_default(model_id: &str, efforts: &[&str]) -> String {
    if (model_id == "gemini-3.5-flash" || model_id == "gemini-3.1-pro")
        && efforts.contains(&ANTIGRAVITY_DEFAULT_REASONING)
    {
        return ANTIGRAVITY_DEFAULT_REASONING.to_string();
    }
    efforts
        .first()
        .map_or(ANTIGRAVITY_DEFAULT_REASONING, |first| *first)
        .to_string()
}

/// `levels` in display order; levels outside the known order keep their own order after it.
fn sort_reasoning_levels(levels: Vec<ReasoningEffortCapability>) -> Vec<ReasoningEffortCapability> {
    let mut ranked: Vec<(usize, ReasoningEffortCapability)> = levels
        .into_iter()
        .enumerate()
        .map(|(index, level)| {
            let rank = REASONING_DISPLAY_ORDER
                .iter()
                .position(|id| *id == level.id)
                .unwrap_or(REASONING_DISPLAY_ORDER.len() + index);
            (rank, level)
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, level)| level).collect()
}

fn reasoning_level(id: &str, label: String) -> ReasoningEffortCapability {
    ReasoningEffortCapability {
        id: id.to_string(),
        label,
        description: None,
    }
}

/// A model with only the fields every Antigravity entry has.
fn base_model(id: String, label: String) -> ProviderModel {
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: None,
        model_id: id.clone(),
        id,
        label,
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: Some(ProviderModelSource::Discovered),
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: Tri::Absent,
    }
}

/// An object built key by key, with JavaScript's property order.
fn js_object(entries: impl IntoIterator<Item = (String, Value)>) -> Object {
    let mut object = Object::new();
    for (key, value) in entries {
        object.insert(key, value);
    }
    ubume_json::js_key_order(&mut object);
    object
}

/// A `raw` record naming the native selectors for each reasoning level.
fn selector_record(provider: &str, selectors: Object) -> Object {
    let mut raw = Object::new();
    raw.insert("provider".into(), Value::String(provider.into()));
    raw.insert("selectors".into(), Value::Object(selectors));
    raw
}

/// The native selectors in a model's `raw` record, when it is one this runtime wrote: a
/// record whose provider is `antigravity` or `google` and whose selectors are an object.
fn selector_table(model: &ProviderModel) -> Option<&Value> {
    let Tri::Value(Value::Object(raw)) = &model.raw else {
        return None;
    };
    if !matches!(
        raw.get("provider").and_then(Value::as_str),
        Some("antigravity" | "google")
    ) {
        return None;
    }
    raw.get("selectors")
        .filter(|selectors| matches!(selectors, Value::Object(_) | Value::Array(_)))
}

/// The selector stored under `key`. Only text counts as a selector; an array is read by
/// index, as JavaScript reads it.
fn selector_entry(selectors: &Value, key: &str) -> Option<String> {
    let entry = match selectors {
        Value::Object(table) => table.get(key),
        Value::Array(items) if ubume_json::is_array_index_key(key) => {
            key.parse::<usize>().ok().and_then(|index| items.get(index))
        }
        _ => None,
    };
    entry.and_then(Value::as_str).map(str::to_string)
}

struct LegacyRow<'a> {
    selector: &'a str,
    label: &'a str,
    base: &'a str,
    variant: Option<&'a str>,
}

/// The display-only format of older `agy` versions: each row is a label, and labels that
/// share a name and differ in a parenthesized variant become one model with one reasoning
/// level per variant.
fn parse_legacy_output(stdout: &str) -> Vec<ProviderModel> {
    let rows: Vec<LegacyRow<'_>> = split_lines(stdout)
        .into_iter()
        .map(js::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let columns = LEGACY_COLUMNS.captures(line);
            let selector = columns
                .as_ref()
                .and_then(|columns| columns.get(1))
                .map_or(line, |group| group.as_str());
            let label = columns
                .as_ref()
                .and_then(|columns| columns.get(2))
                .map_or(line, |group| js::trim(group.as_str()));
            let variant = VARIANT_LABEL.captures(label);
            LegacyRow {
                selector,
                label,
                base: variant
                    .as_ref()
                    .and_then(|groups| groups.get(1))
                    .map_or(label, |group| js::trim(group.as_str())),
                variant: variant
                    .as_ref()
                    .and_then(|groups| groups.get(2))
                    .map(|group| js::trim(group.as_str())),
            }
        })
        .collect();
    let mut base_counts: HashMap<&str, usize> = HashMap::new();
    for row in &rows {
        *base_counts.entry(row.base).or_default() += 1;
    }

    let mut models: Vec<ProviderModel> = Vec::new();
    let mut grouped: HashMap<&str, usize> = HashMap::new();
    for row in &rows {
        let variant = match row.variant {
            Some(variant) if base_counts.get(row.base).copied().unwrap_or(0) > 1 => variant,
            _ => {
                let model_id = normalize_agy_id(row.selector);
                let mut model = base_model(model_id, row.label.to_string());
                model.description = Some(format!("Discovered from agy models: {}", row.label));
                model.raw = Tri::Value(Value::Object(selector_record(
                    "antigravity",
                    js_object([(String::new(), Value::String(row.selector.into()))]),
                )));
                models.push(model);
                continue;
            }
        };

        let effort_id = normalize_agy_id(variant);
        let family = selector_family(row.selector, &effort_id);
        let model_id = normalize_agy_id(family.unwrap_or(row.base));
        let level = reasoning_level(&effort_id, format_variant_label(variant));
        if let Some(&index) = grouped.get(row.base) {
            let existing = &models[index];
            let mut levels = existing
                .supported_reasoning_levels
                .clone()
                .unwrap_or_default();
            levels.push(level);
            let levels = sort_reasoning_levels(levels);
            // Entries built here always hold their selectors as an object.
            let mut selectors: Vec<(String, Value)> = match selector_table(existing) {
                Some(Value::Object(table)) => table
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            selectors.push((effort_id.clone(), Value::String(row.selector.into())));
            let ids: Vec<&str> = levels.iter().map(|level| level.id.as_str()).collect();
            let default = preferred_default(&model_id, &ids);
            let mut updated = existing.clone();
            updated.default_reasoning_level = Some(default);
            updated.supported_reasoning_levels = Some(levels);
            updated.raw = Tri::Value(Value::Object(selector_record(
                "antigravity",
                js_object(selectors),
            )));
            models[index] = updated;
            continue;
        }

        let mut model = base_model(model_id.clone(), row.base.to_string());
        model.description =
            Some("Discovered from agy models. Select an advertised variant with ←/→.".to_string());
        model.default_reasoning_level = Some(preferred_default(&model_id, &[&effort_id]));
        model.supported_reasoning_levels = Some(vec![level]);
        model.raw = Tri::Value(Value::Object(selector_record(
            "antigravity",
            js_object([(effort_id.clone(), Value::String(row.selector.into()))]),
        )));
        grouped.insert(row.base, models.len());
        models.push(model);
    }
    models
}

/// `selector.match(new RegExp("^(.*?)-" + effort_id + "$", "i"))?.[1]`. The reference puts
/// the id into the pattern unescaped, so a `.` in it matches any character there.
fn selector_family<'a>(selector: &'a str, effort_id: &str) -> Option<&'a str> {
    let mut source = format!(r"\A([^{LINE_END}]*?)-");
    for scalar in effort_id.chars() {
        if scalar == '.' {
            source.push_str(&format!("[^{LINE_END}]"));
        } else if scalar.is_ascii_alphabetic() {
            source.push_str(&ignoring_case(&scalar.to_string()));
        } else {
            source.push_str(&regex::escape(&scalar.to_string()));
        }
    }
    source.push_str(r"\z");
    let family = Regex::new(&source).ok()?;
    family
        .captures(selector)
        .and_then(|groups| groups.get(1))
        .map(|group| group.as_str())
}

/// The aliases a discovered model answers to: its label as an id, and for the two Claude
/// thinking models the ids older versions saved.
fn label_aliases(label: &str) -> Vec<Value> {
    let normalized = normalize_agy_id(label);
    let legacy = match normalized.as_str() {
        "claude-sonnet-4.6-thinking" => Some("claude-sonnet-4-6-think"),
        "claude-opus-4.6-thinking" => Some("claude-opus-4-6-think"),
        _ => None,
    };
    let mut aliases = vec![Value::String(normalized)];
    aliases.extend(legacy.map(|alias| Value::String(alias.into())));
    aliases
}

/// The family a selector belongs to: the selector without a trailing reasoning variant.
fn variant_family(model_id: &str) -> &str {
    VARIANT_SUFFIX
        .find(model_id)
        .map_or(model_id, |found| &model_id[..found.start()])
}

/// Parses `agy models` output into models without rewriting the identities it advertises.
///
/// The current format is a two-column table of the exact selector and a display label.
/// Selectors that differ only in a reasoning suffix (`-low` … `-max`) share their levels;
/// a lone suffixed selector is a fixed model. Output without any two-column row is read in
/// the older display-only format.
pub fn parse_agy_models_output(stdout: &str) -> Vec<ProviderModel> {
    if !split_lines(stdout)
        .into_iter()
        .any(|line| TWO_COLUMNS.is_match(js::trim(line)))
    {
        let sanitized = sanitize_terminal_output(stdout);
        let legacy: Vec<&str> = split_lines(&sanitized)
            .into_iter()
            .filter(|line| LEGACY_NAME.is_match(js::trim(line)))
            .collect();
        return parse_legacy_output(&legacy.join("\n"));
    }

    let sanitized = sanitize_terminal_output(stdout);
    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    for line in split_lines(&sanitized) {
        let row = js::trim(line);
        if row.is_empty() || HEADER_ROW.is_match(row) {
            continue;
        }
        let columns = TWO_COLUMNS.captures(row);
        let (selector, label) = match &columns {
            Some(columns) => (
                columns.get(1).map_or(row, |group| group.as_str()),
                columns.get(2).map_or(row, |group| js::trim(group.as_str())),
            ),
            None if BARE_SELECTOR.is_match(row) => (row, row),
            None => continue,
        };
        let variant = VARIANT_SUFFIX
            .captures(selector)
            .and_then(|groups| groups.get(1))
            .map(|group| group.as_str().to_ascii_lowercase());
        let levels = variant
            .as_ref()
            .map(|variant| vec![reasoning_level(variant, format_variant_label(variant))]);

        let mut model = base_model(selector.to_string(), label.to_string());
        model.canonical_id = variant
            .as_ref()
            .map(|variant| selector[..selector.len() - variant.len() - 1].to_string());
        model.provider_id = Some(ProviderId::Google);
        model.deployment = Some(ModelDeployment::Remote);
        model.available = Tri::Value(true);
        model.default_reasoning_level = variant.clone();
        model.supported_reasoning_levels = levels.clone();
        model.reasoning_control = Some(match (&variant, levels) {
            (Some(variant), Some(levels)) => ReasoningControl::Levels {
                levels,
                r#default: variant.clone(),
                transport: ReasoningTransport::Variant,
            },
            _ => ReasoningControl::Unknown,
        });
        let mut selectors = vec![(String::new(), Value::String(selector.into()))];
        if let Some(variant) = &variant {
            selectors.push((variant.clone(), Value::String(selector.into())));
        }
        let mut raw = selector_record("google", js_object(selectors));
        raw.insert("aliases".into(), Value::Array(label_aliases(label)));
        model.raw = Tri::Value(Value::Object(raw));
        models.insert(selector.to_string(), model);
    }

    let listed: Vec<ProviderModel> = models.into_values().collect();
    listed
        .iter()
        .map(|model| {
            let family = variant_family(&model.model_id);
            let siblings: Vec<&ProviderModel> = listed
                .iter()
                .filter(|item| variant_family(&item.model_id) == family)
                .collect();
            let Some(ReasoningControl::Levels {
                r#default,
                transport,
                ..
            }) = &model.reasoning_control
            else {
                return model.clone();
            };
            let mut next = model.clone();
            if siblings.len() == 1 {
                next.supported_reasoning_levels = None;
                next.default_reasoning_level = None;
                next.reasoning_control = Some(ReasoningControl::Fixed {
                    label: model.label.clone(),
                });
                return next;
            }
            let levels = sort_reasoning_levels(
                siblings
                    .iter()
                    .flat_map(|item| item.supported_reasoning_levels.clone().unwrap_or_default())
                    .collect(),
            );
            let mut selectors = vec![(String::new(), Value::String(model.model_id.clone()))];
            selectors.extend(siblings.iter().map(|item| {
                (
                    item.default_reasoning_level
                        .clone()
                        .unwrap_or_else(|| "null".to_string()),
                    Value::String(item.model_id.clone()),
                )
            }));
            next.supported_reasoning_levels = Some(levels.clone());
            next.reasoning_control = Some(ReasoningControl::Levels {
                levels,
                r#default: r#default.clone(),
                transport: *transport,
            });
            if let Tri::Value(Value::Object(raw)) = &mut next.raw {
                raw.insert("provider".into(), Value::String("google".into()));
                raw.insert("selectors".into(), Value::Object(js_object(selectors)));
            }
            next
        })
        .collect()
}

/// Re-reads a saved list whose entries still carry raw two-column rows as their selectors,
/// as an older build saved them. Any other list is returned as it is, and so is one that
/// yields no models.
pub(crate) fn normalize_cached_models(models: Vec<ProviderModel>) -> Vec<ProviderModel> {
    let rows: Vec<Option<String>> = models
        .iter()
        .map(|model| selector_table(model).and_then(|table| selector_entry(table, "")))
        .collect();
    if !rows
        .iter()
        .flatten()
        .any(|row| !row.is_empty() && TWO_COLUMNS.is_match(row))
    {
        return models;
    }
    let text = rows
        .iter()
        .flatten()
        .filter(|row| !row.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    let normalized = parse_agy_models_output(&text);
    if normalized.is_empty() {
        models
    } else {
        normalized
    }
}

/// A saved model id and the reasoning level it carried, after migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigratedModelId {
    /// The model id to save and look up.
    pub model_id: String,
    /// The reasoning level an older id encoded; `None` when it did not.
    pub reasoning: Option<String>,
}

/// Maps the compound model ids an earlier Antigravity integration saved (such as
/// `gemini-3.5-flash-high`) to the model family and the reasoning level they encoded. Any
/// other id is returned unchanged.
pub fn migrate_antigravity_legacy_model_id(model_id: &str) -> MigratedModelId {
    let (id, reasoning) = match model_id {
        "gemini-3.5-flash-high" => ("gemini-3.5-flash", Some("high")),
        "gemini-3.5-flash-medium" => ("gemini-3.5-flash", Some("medium")),
        "gemini-3.5-flash-low" => ("gemini-3.5-flash", Some("low")),
        "gemini-3.1-pro-high" => ("gemini-3.1-pro", Some("high")),
        "gemini-3.1-pro-low" => ("gemini-3.1-pro", Some("low")),
        "claude-sonnet-4-6-think" => ("claude-sonnet-4.6-thinking", None),
        "claude-opus-4-6-think" => ("claude-opus-4.6-thinking", None),
        "gpt-oss-120b" => ("gpt-oss-120b-medium", None),
        other => (other, None),
    };
    MigratedModelId {
        model_id: id.to_string(),
        reasoning: reasoning.map(str::to_string),
    }
}

/// The native selector `agy` is run with for a saved model and reasoning level, exactly as
/// `agy models` advertised it; `None` when the list does not offer that pair. A model is
/// found by id, canonical id or advertised alias, or by a label matching a migrated legacy
/// id. A model without levels has a selector only when no reasoning is asked for; without a
/// reasoning level the model's default is used. Nothing is guessed.
pub fn get_agy_model_selector(
    model_id: &str,
    reasoning: Option<&str>,
    models: &[ProviderModel],
) -> Option<String> {
    let model = resolve_catalog_model(models, model_id).or_else(|| {
        let migrated = migrate_antigravity_legacy_model_id(model_id).model_id;
        models
            .iter()
            .find(|item| normalize_agy_id(&item.label) == migrated)
    })?;
    let selectors = selector_table(model)?;
    let reasoning = reasoning.filter(|reasoning| !reasoning.is_empty());
    if model
        .supported_reasoning_levels
        .as_ref()
        .is_none_or(Vec::is_empty)
    {
        return match reasoning {
            Some(_) => None,
            None => selector_entry(selectors, ""),
        };
    }
    if let Some(reasoning) = reasoning {
        return selector_entry(selectors, reasoning);
    }
    let effort = model
        .default_reasoning_level
        .as_deref()
        .filter(|effort| !effort.is_empty())?;
    selector_entry(selectors, effort)
}

/// The label shown for a Google model id: the label of the active model with that id,
/// else the known label of the (migrated) id, else the id itself. The execution id is never
/// changed.
pub fn antigravity_model_label(model_id: &str, active_models: &[ProviderModel]) -> String {
    if let Some(found) = active_models
        .iter()
        .find(|model| model.id == model_id || model.model_id == model_id)
    {
        return found.label.clone();
    }
    let known = match migrate_antigravity_legacy_model_id(model_id)
        .model_id
        .as_str()
    {
        "gemini-3.5-flash" => "Gemini 3.5 Flash",
        "gemini-3.1-pro" => "Gemini 3.1 Pro",
        "claude-sonnet-4.6-thinking" => "Claude Sonnet 4.6 (Thinking)",
        "claude-opus-4.6-thinking" => "Claude Opus 4.6 (Thinking)",
        "gpt-oss-120b-medium" => "GPT-OSS 120B",
        _ => model_id,
    };
    known.to_string()
}

/// The reasoning levels reported by `agy --model <id> -p /effort --output-format json`,
/// applied to `model`; `None` when the output changes nothing.
///
/// A model whose effort is not adjustable becomes fixed ("Thinking (provider-managed)").
/// An adjustable one gets the reported levels (lower-case words only), its current level as
/// the default, and the effort passed as a parameter to the same selector.
pub fn agy_effort_metadata(model: &ProviderModel, output: &str) -> Option<ProviderModel> {
    let body = ubume_json::parse(output).ok()?;
    let data = match &body {
        Value::Object(body) => match body.get("command") {
            Some(Value::Object(command))
                if command.get("name").and_then(Value::as_str) == Some("effort") =>
            {
                command.get("data")
            }
            _ => None,
        },
        _ => None,
    };
    let data = match data {
        Some(Value::Object(data)) => data,
        _ => return None,
    };
    match data.get("adjustable") {
        Some(Value::Bool(false)) => {
            let mut fixed = model.clone();
            fixed.supported_reasoning_levels = None;
            fixed.default_reasoning_level = None;
            fixed.reasoning_control = Some(ReasoningControl::Fixed {
                label: "Thinking (provider-managed)".to_string(),
            });
            return Some(fixed);
        }
        Some(Value::Bool(true)) => {}
        _ => return None,
    }
    let Some(Value::Array(available)) = data.get("available") else {
        return None;
    };
    let ids: Vec<&str> = available
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_lowercase()))
        })
        .collect::<Option<Vec<_>>>()?;
    let levels: Vec<ReasoningEffortCapability> = ids
        .iter()
        .map(|id| reasoning_level(id, format_variant_label(id)))
        .collect();
    let first = levels.first()?;
    let current = data.get("current").and_then(Value::as_str);
    let selected = match current {
        Some(current) if levels.iter().any(|level| level.id == current) => current.to_string(),
        _ => first.id.clone(),
    };
    let mut selectors = vec![(String::new(), Value::String(model.model_id.clone()))];
    selectors.extend(
        levels
            .iter()
            .map(|level| (level.id.clone(), Value::String(model.model_id.clone()))),
    );
    let mut updated = model.clone();
    updated.supported_reasoning_levels = Some(levels.clone());
    updated.default_reasoning_level = Some(selected.clone());
    updated.reasoning_control = Some(ReasoningControl::Levels {
        levels,
        r#default: selected,
        transport: ReasoningTransport::Parameter,
    });
    updated.raw = Tri::Value(Value::Object(selector_record(
        "antigravity",
        js_object(selectors),
    )));
    Some(updated)
}

/// [`agy_effort_metadata`] as a whole model: `model` itself when the output changes nothing.
pub fn apply_agy_effort_metadata(model: &ProviderModel, output: &str) -> ProviderModel {
    agy_effort_metadata(model, output).unwrap_or_else(|| model.clone())
}

crate::string_enum! {
    /// The `agy --mode` a run uses. Antigravity cannot route approval prompts to Ubume, so
    /// this mode alone decides what runs.
    pub enum AgyPermissionMode {
        Plan = "plan",
        AcceptEdits = "accept-edits",
        Auto = "auto",
    }
}

/// The `--mode` for a request: `plan` for plan runs and read-only mode, `auto` for full
/// access, `accept-edits` otherwise. Permissions are never skipped.
pub fn agy_permission_mode(request: &ProviderChatRequest) -> AgyPermissionMode {
    if request.run_intent == Some(RunIntent::Plan) || request.runtime.mode == Mode::Suggest {
        return AgyPermissionMode::Plan;
    }
    if request.runtime.mode == Mode::FullAuto {
        AgyPermissionMode::Auto
    } else {
        AgyPermissionMode::AcceptEdits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_at_a_line_feed_with_an_optional_carriage_return() {
        assert_eq!(split_lines("a\r\nb\r\r\nc\r"), ["a", "b\r", "c\r"]);
        assert_eq!(split_lines(""), [""]);
        assert_eq!(split_lines("\n"), ["", ""]);
    }

    #[test]
    fn variant_labels_capitalize_each_word() {
        assert_eq!(format_variant_label("extra_high"), "Extra High");
        assert_eq!(format_variant_label("XHIGH"), "Xhigh");
        assert_eq!(format_variant_label("--"), "--");
        assert_eq!(format_variant_label(""), "");
        assert_eq!(format_variant_label("ß"), "SS");
        assert_eq!(format_variant_label("𐐨AB"), "𐐨ab");
    }

    #[test]
    fn ids_keep_only_lower_case_letters_digits_and_dots() {
        assert_eq!(normalize_agy_id("Gemini 3.5 Flash"), "gemini-3.5-flash");
        assert_eq!(normalize_agy_id("--A__b--"), "a-b");
        assert_eq!(normalize_agy_id("İx"), "i-x");
        assert_eq!(normalize_agy_id("!!!"), "");
    }

    #[test]
    fn unknown_levels_follow_the_known_order_in_their_own_order() {
        let levels = ["nano", "high", "ultra", "low"]
            .iter()
            .map(|id| reasoning_level(id, (*id).to_string()))
            .collect();
        let sorted: Vec<String> = sort_reasoning_levels(levels)
            .into_iter()
            .map(|level| level.id)
            .collect();
        assert_eq!(sorted, ["low", "high", "nano", "ultra"]);
    }

    #[test]
    fn a_dot_in_a_variant_id_matches_any_character_of_the_selector() {
        assert_eq!(selector_family("model-1x5", "1.5"), Some("model"));
        assert_eq!(selector_family("Model-HIGH", "high"), Some("Model"));
        assert_eq!(selector_family("model-high", "low"), None);
    }
}
