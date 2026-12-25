//! Discovers Claude Code's models and reasoning metadata from its own commands, its installed
//! package, its settings files and, when all of those fail, the fallback aliases.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde::Serialize;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::failures::pattern::JsRegex;
use super::models::{
    anthropic_fallback_models, get_claude_code_effort_levels, get_known_claude_code_effort,
};
use super::types::{
    DiagnosticValue, Diagnostics, ModelDiscoveryKind, ProviderModel, ProviderModelSource,
    ReasoningControl, ReasoningEffortSource, ReasoningTransport,
};
use crate::clock::Clock;
use crate::executables::executable_resolver::{
    CachedExecutableOptions, RunCommandFn, build_claude_spawn_spec, default_run_command,
    resolve_claude_executable,
};
use crate::host::Host;
use crate::path::Flavor;
use crate::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use crate::process::process_validation::RealFiles;

const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
const EFFORT_ORDER: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

static VERSIONED_ID: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?-u:\b)claude-(?:fable|opus|sonnet|haiku)-([0-9]+)(?:-([0-9]+))?(?-u:\b)")
        .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});
static METADATA_ID: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"(?-u)\bclaude-(fable|opus|sonnet|haiku)-([0-9]+)(?:-([0-9]{1,2}))?\b",
    )
    .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});
static VERSIONED_LABEL: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^(?:claude\s+)?(?:fable|opus|sonnet|haiku)\s+(\d+(?:\.\d+)?)\b",
        false,
    )
});
static VAGUE_LABEL: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(?:claude\s+)?(?:fable|opus|sonnet|haiku)$", true));
static MODEL_LIST: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"model\s+list", false));
static MODELS_LIST: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"models\s+list", false));
static MODELS_WORD: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\bmodels\b", false));
static THIRD_PARTY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new("bedrock|vertex|foundry", true));

crate::string_enum! {
    /// Where a Claude Code model entry or its effort levels came from.
    pub enum ClaudeCodeModelSource {
        ClaudeCode = "claude-code",
        ClaudeCodeCommand = "claude-code-command",
        ClaudeCodePackage = "claude-code-package",
        ClaudeCodeCache = "claude-code-cache",
        ClaudeCodeConfig = "claude-code-config",
        Config = "config",
        Settings = "settings",
        Fallback = "fallback",
    }
}

impl ClaudeCodeModelSource {
    /// The same source as a shared model source.
    pub fn model_source(self) -> ProviderModelSource {
        ProviderModelSource::from_id(self.id()).unwrap_or(ProviderModelSource::Fallback)
    }

    /// The same source as an effort source.
    pub fn effort_source(self) -> ReasoningEffortSource {
        ReasoningEffortSource::from_id(self.id()).unwrap_or(ReasoningEffortSource::Fallback)
    }
}

/// What `claude auth status` reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeAuthInfo {
    pub logged_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
}

/// One model Claude Code offers, with where its facts came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeModel {
    pub label: String,
    pub family: String,
    /// The name passed to `--model`.
    pub value: String,
    /// The versioned model the name stands for, when known.
    pub canonical_id: String,
    pub source: ClaudeCodeModelSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub is_fallback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovery_kind: Option<ModelDiscoveryKind>,
    pub effort_levels: Vec<String>,
    pub default_effort: String,
    pub effort_source: ClaudeCodeModelSource,
    /// Whether the effort levels were confirmed by Claude Code itself.
    pub effort_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_control: Option<ReasoningControl>,
}

/// The settings facts a discovery reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSettingsSummary {
    /// The last settings file read.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_models: Option<Vec<String>>,
}

/// Everything one discovery learned about the installed Claude Code.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeCapabilityDiscovery {
    /// Always `anthropic`.
    pub provider: &'static str,
    /// Always `claude-code-cli`.
    pub backend: &'static str,
    pub resolved_command: String,
    pub auth: ClaudeCodeAuthInfo,
    pub models: Vec<ClaudeCodeModel>,
    pub model_source: ClaudeCodeModelSource,
    /// When the discovery ran, as an ISO 8601 date.
    pub discovered_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<ClaudeSettingsSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Diagnostics>,
}

/// What [`discover_claude_code_capabilities`] runs and reads.
#[derive(Clone, Default)]
pub struct DiscoverClaudeCodeOptions<'a> {
    pub cwd: String,
    /// Runs every command, `where.exe` included; the real runner when absent.
    pub run_command: Option<RunCommandFn<'a>>,
    /// A Claude Code path the user configured.
    pub configured_path: Option<String>,
    /// One settings file to read instead of the usual layers; `Null` reads none. Absent reads
    /// the user, project, local and managed settings.
    pub settings_path: Tri<String>,
    /// Limit per command; 10 seconds when absent.
    pub timeout_ms: Option<f64>,
    /// Files to search for model ids instead of the installed executable.
    pub metadata_paths: Option<Vec<String>>,
    /// The managed settings file to read instead of the system one, for tests.
    pub managed_settings_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ClaudeSettingsInfo {
    path: String,
    model: Option<String>,
    effort_level: Option<String>,
    available_models: Option<Vec<String>>,
    models: Option<Vec<ClaudeCodeModel>>,
    env: Option<Object>,
    model_settings: Option<Object>,
    max_effort_level: Option<String>,
}

/// A string with something besides whitespace, trimmed.
fn read_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) if !js::trim(text).is_empty() => Some(js::trim(text).to_string()),
        _ => None,
    }
}

fn read_string_array(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    let result: Vec<String> = items
        .iter()
        .filter_map(|item| read_string(Some(item)))
        .collect();
    (!result.is_empty()).then_some(result)
}

/// The first of `keys` whose value is neither missing nor null: `a ?? b ?? c`.
fn coalesce<'a>(record: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| record.get(*key).filter(|value| !value.is_null()))
}

/// Reads `claude auth status --json` output; anything malformed is `None`, never signed in.
pub fn parse_claude_auth_status(stdout: &str) -> Option<ClaudeCodeAuthInfo> {
    let Ok(Value::Object(parsed)) = ubume_json::parse(js::trim(stdout)) else {
        return None;
    };
    Some(ClaudeCodeAuthInfo {
        logged_in: parsed.get("loggedIn") == Some(&Value::Bool(true)),
        auth_method: read_string(parsed.get("authMethod")),
        api_provider: read_string(parsed.get("apiProvider")),
        subscription_type: read_string(parsed.get("subscriptionType")),
    })
}

fn is_line_terminator(scalar: char) -> bool {
    matches!(scalar, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// The help text of one option, with its wrapped continuation lines:
/// `/^[ \t]*<option>\b[^\r\n]*(?:\r?\n(?![ \t]*-|\S)[^\r\n]*)*/im`. Wrapping stops at the
/// next option, so another option's choices are never read as this one's.
fn help_option_section<'a>(text: &'a str, option: &str) -> Option<&'a str> {
    let line_end = |from: usize| {
        text[from..]
            .find(['\r', '\n'])
            .map_or(text.len(), |offset| from + offset)
    };
    let mut previous: Option<char> = None;
    for (start, scalar) in text.char_indices() {
        let at_line_start = previous.is_none_or(is_line_terminator);
        previous = Some(scalar);
        if !at_line_start {
            continue;
        }
        let rest = &text[start..];
        let indent = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let name_start = start + indent;
        let name_end = name_start + option.len();
        let Some(name) = text.get(name_start..name_end) else {
            continue;
        };
        if !name.eq_ignore_ascii_case(option) {
            continue;
        }
        if text[name_end..]
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            continue;
        }
        let mut end = line_end(name_end);
        loop {
            let after = if text[end..].starts_with("\r\n") {
                end + 2
            } else if text[end..].starts_with('\n') {
                end + 1
            } else {
                break;
            };
            let next = &text[after..];
            if next.trim_start_matches([' ', '\t']).starts_with('-')
                || next
                    .chars()
                    .next()
                    .is_some_and(|scalar| !js::is_whitespace(scalar))
            {
                break;
            }
            end = line_end(after);
        }
        return Some(&text[start..end]);
    }
    None
}

/// The first parenthesized text with something in it: `/\(([^)]+)\)/`.
fn parenthesized(text: &str) -> Option<&str> {
    for (open, _) in text.match_indices('(') {
        let inside = &text[open + 1..];
        let close = inside.find(')')?;
        if close > 0 {
            return Some(&inside[..close]);
        }
    }
    None
}

fn is_effort_id(level: &str) -> bool {
    let mut bytes = level.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
}

/// The effort choices `claude --help` advertises for `--effort`; `None` when it advertises
/// none, so no levels are invented.
pub fn parse_claude_effort_levels_from_help(help_text: &str) -> Option<Vec<String>> {
    let section = help_option_section(help_text, "--effort")?;
    let inside = parenthesized(section)?;
    let levels: Vec<String> = inside
        .split(',')
        .map(js::trim)
        .filter(|level| is_effort_id(level))
        .map(str::to_string)
        .collect();
    (!levels.is_empty()).then_some(levels)
}

/// The `--permission-mode` choices `claude --help` advertises; `None` when it lists none.
pub fn parse_claude_permission_modes_from_help(help_text: &str) -> Option<Vec<String>> {
    let section = help_option_section(help_text, "--permission-mode")?;
    let after = &section[section.find("choices:")? + "choices:".len()..];
    let after = after.trim_start_matches(js::is_whitespace);
    let choices = &after[..after.find(')')?];
    let mut modes = Vec::new();
    let mut rest = choices;
    while let Some(open) = rest.find('"') {
        let candidate = &rest[open + 1..];
        let letters = candidate
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        if letters > 0 && candidate.as_bytes().get(letters) == Some(&b'"') {
            modes.push(candidate[..letters].to_string());
            rest = &candidate[letters + 1..];
        } else {
            rest = candidate;
        }
    }
    (!modes.is_empty()).then_some(modes)
}

/// Whether `option` appears with a word boundary after it.
fn mentions_option(text: &str, option: &str) -> bool {
    text.match_indices(option).any(|(index, _)| {
        !text[index + option.len()..]
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

/// Whether the tool can send permission prompts to a host over stream-json input
/// (`--input-format stream-json` with `--permission-prompt-tool stdio`).
pub fn claude_help_supports_host_approvals(help_text: &str) -> bool {
    mentions_option(help_text, "--input-format")
        && (mentions_option(help_text, "--permission-prompt")
            || mentions_option(help_text, "--permission-prompts"))
}

fn model_family_from_value(value: &str) -> &'static str {
    let normalized = value.to_lowercase();
    if normalized.contains("fable") {
        "fable"
    } else if normalized.contains("opus") {
        "opus"
    } else if normalized.contains("haiku") {
        "haiku"
    } else {
        "sonnet"
    }
}

fn fallback_model_by_family(family: &str) -> Option<ProviderModel> {
    anthropic_fallback_models()
        .into_iter()
        .find(|model| model.family.as_deref() == Some(family) || model.model_id == family)
}

fn fallback_effort_ids(family: &str) -> Vec<String> {
    fallback_model_by_family(family)
        .and_then(|model| model.supported_reasoning_levels)
        .map(|levels| levels.into_iter().map(|level| level.id).collect())
        .unwrap_or_default()
}

fn fallback_default_effort(family: &str) -> String {
    fallback_model_by_family(family)
        .and_then(|model| model.default_reasoning_level)
        .unwrap_or_else(|| "medium".to_string())
}

fn title_case_family(family: &str) -> &'static str {
    match family {
        "fable" => "Fable",
        "opus" => "Opus",
        "haiku" => "Haiku",
        _ => "Sonnet",
    }
}

fn version_from_model_text(value: &str) -> Option<String> {
    let normalized = js::trim(value).to_lowercase();
    if let Some(captures) = VERSIONED_ID.captures(&normalized) {
        let major = captures.get(1).map_or("", |group| group.as_str());
        return Some(match captures.get(2) {
            Some(minor) => format!("{major}.{}", minor.as_str()),
            None => major.to_string(),
        });
    }
    VERSIONED_LABEL.first_group(&normalized)
}

fn compare_version_strings(left: &str, right: &str) -> std::cmp::Ordering {
    let parts = |text: &str| -> Vec<f64> { text.split('.').map(parse_int).collect() };
    let (left, right) = (parts(left), parts(right));
    for index in 0..left.len().max(right.len()) {
        let read = |list: &[f64]| {
            list.get(index)
                .copied()
                .filter(|value| value.is_finite())
                .unwrap_or(0.0)
        };
        let (l, r) = (read(&left), read(&right));
        if l != r {
            return l.total_cmp(&r);
        }
    }
    std::cmp::Ordering::Equal
}

/// `Number.parseInt(text, 10)`: leading whitespace, a sign, then decimal digits; NaN without
/// digits.
fn parse_int(text: &str) -> f64 {
    let trimmed = js::trim_start(text);
    let (sign, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (-1.0, &trimmed[1..]),
        Some(b'+') => (1.0, &trimmed[1..]),
        _ => (1.0, trimmed),
    };
    let run: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if run.is_empty() {
        return f64::NAN;
    }
    sign * run.parse::<f64>().unwrap_or(f64::INFINITY)
}

fn is_vague_claude_family_label(value: &str) -> bool {
    VAGUE_LABEL.is_match(js::trim(value))
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `/^claude\b/i.test(text)`.
fn starts_with_claude_word(text: &str) -> bool {
    text.get(..6)
        .is_some_and(|head| head.eq_ignore_ascii_case("claude"))
        && !text.as_bytes().get(6).copied().is_some_and(is_word_byte)
}

/// `text.replace(/\b(opus|sonnet|haiku)\b/i, replacement)`.
fn replace_family_word(text: &str, replacement: &str) -> String {
    let bytes = text.as_bytes();
    for start in 0..bytes.len() {
        if start > 0 && is_word_byte(bytes[start - 1]) {
            continue;
        }
        for word in ["opus", "sonnet", "haiku"] {
            let end = start + word.len();
            if text
                .get(start..end)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(word))
                && !bytes.get(end).copied().is_some_and(is_word_byte)
            {
                return format!("{}{replacement}{}", &text[..start], &text[end..]);
            }
        }
    }
    text.to_string()
}

fn normalize_claude_display_label(value: &str, raw_label: Option<&str>) -> String {
    let family = model_family_from_value(value);
    let family_label = title_case_family(family);
    let value_version = version_from_model_text(value);
    if let Some(raw) = raw_label.map(js::trim).filter(|raw| !raw.is_empty()) {
        if version_from_model_text(raw).is_some() {
            let prefixed = if starts_with_claude_word(raw) {
                raw.to_string()
            } else {
                format!("Claude {raw}")
            };
            return replace_family_word(&prefixed, family_label);
        }
        if !is_vague_claude_family_label(raw) && value_version.is_none() {
            return raw.to_string();
        }
    }
    match value_version {
        Some(version) => format!("Claude {family_label} {version}"),
        None => format!("Claude {family_label} (version unknown)"),
    }
}

fn normalize_effort_ids(value: Option<&Value>, fallback_family: &str) -> Vec<String> {
    if let Some(Value::Array(items)) = value {
        let mut seen = HashSet::new();
        return items
            .iter()
            .filter_map(|item| read_string(Some(item)))
            .filter(|id| seen.insert(id.clone()))
            .collect();
    }
    match read_string_array(value) {
        Some(ids) if !ids.is_empty() => ids,
        _ => fallback_effort_ids(fallback_family),
    }
}

fn normalize_claude_code_model(
    raw: &Value,
    source: ClaudeCodeModelSource,
) -> Option<ClaudeCodeModel> {
    if let Value::String(text) = raw {
        let value = js::trim(text);
        if value.is_empty() {
            return None;
        }
        let family = model_family_from_value(value);
        return Some(ClaudeCodeModel {
            label: normalize_claude_display_label(value, None),
            family: family.to_string(),
            value: value.to_string(),
            canonical_id: value.to_string(),
            source,
            version: version_from_model_text(value),
            is_fallback: source == ClaudeCodeModelSource::Fallback,
            discovery_kind: None,
            effort_levels: fallback_effort_ids(family),
            default_effort: fallback_default_effort(family),
            effort_source: ClaudeCodeModelSource::Fallback,
            effort_verified: false,
            description: (source == ClaudeCodeModelSource::Settings)
                .then(|| "Claude settings model".to_string()),
            reasoning_control: None,
        });
    }
    let raw = raw.as_object()?;
    let value = read_string(coalesce(raw, &["value", "model", "modelId", "id", "name"]))?;
    let family = read_string(raw.get("family"))
        .unwrap_or_else(|| model_family_from_value(&value).to_string());
    let raw_effort_array = coalesce(
        raw,
        &[
            "effortLevels",
            "effort_levels",
            "supportedEfforts",
            "supported_efforts",
        ],
    );
    let effort_levels = normalize_effort_ids(raw_effort_array, &family);
    let default_effort = read_string(coalesce(
        raw,
        &[
            "defaultEffort",
            "default_effort",
            "effortLevel",
            "effort_level",
        ],
    ))
    .unwrap_or_else(|| fallback_default_effort(&family));
    let has_raw_effort_array = raw_effort_array.is_some_and(Value::is_array);
    let raw_control = raw.get("reasoningControl").and_then(Value::as_object);
    let control_kind = raw_control.and_then(|control| control.get("kind").and_then(Value::as_str));
    let reasoning_control = match (control_kind, raw_control) {
        (Some("fixed"), Some(control)) if control.get("label").is_some_and(Value::is_string) => {
            Some(ReasoningControl::Fixed {
                label: control
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        }
        (Some("unsupported"), _) => Some(ReasoningControl::Unsupported),
        (Some("unknown"), _) => Some(ReasoningControl::Unknown),
        _ if has_raw_effort_array && effort_levels.is_empty() => {
            Some(ReasoningControl::Unsupported)
        }
        _ => None,
    };
    let canonical_id = read_string(coalesce(raw, &["canonicalId", "canonical_id"]))
        .unwrap_or_else(|| value.clone());
    let raw_label = read_string(coalesce(raw, &["label", "displayName", "display_name"]));
    let version = version_from_model_text(&canonical_id)
        .or_else(|| version_from_model_text(&value))
        .or_else(|| version_from_model_text(raw_label.as_deref().unwrap_or("")));
    let default_effort = if effort_levels.contains(&default_effort) {
        default_effort
    } else {
        effort_levels
            .first()
            .cloned()
            .unwrap_or_else(|| "medium".to_string())
    };
    Some(ClaudeCodeModel {
        label: normalize_claude_display_label(&value, raw_label.as_deref()),
        family,
        value,
        canonical_id,
        source,
        version,
        is_fallback: source == ClaudeCodeModelSource::Fallback,
        discovery_kind: Some(
            if read_string(coalesce(raw, &["discoveryKind", "discovery_kind"])).as_deref()
                == Some("aliases")
            {
                ModelDiscoveryKind::Aliases
            } else {
                ModelDiscoveryKind::Models
            },
        ),
        effort_levels,
        default_effort,
        effort_source: if has_raw_effort_array {
            source
        } else {
            ClaudeCodeModelSource::Fallback
        },
        effort_verified: matches!(
            source,
            ClaudeCodeModelSource::ClaudeCode
                | ClaudeCodeModelSource::ClaudeCodeCommand
                | ClaudeCodeModelSource::ClaudeCodePackage
        ) && has_raw_effort_array,
        description: read_string(raw.get("description")),
        reasoning_control,
    })
}

fn dedupe_models(models: Vec<ClaudeCodeModel>) -> Vec<ClaudeCodeModel> {
    let mut seen = HashSet::new();
    models
        .into_iter()
        .filter(|model| seen.insert(model.value.to_lowercase()))
        .collect()
}

fn fallback_claude_models() -> Vec<ClaudeCodeModel> {
    anthropic_fallback_models()
        .into_iter()
        .map(|model| ClaudeCodeModel {
            label: model.label.clone(),
            family: model
                .family
                .clone()
                .unwrap_or_else(|| model.model_id.clone()),
            value: model.model_id.clone(),
            canonical_id: model
                .canonical_id
                .clone()
                .unwrap_or_else(|| model.model_id.clone()),
            source: ClaudeCodeModelSource::Fallback,
            version: None,
            is_fallback: true,
            discovery_kind: Some(ModelDiscoveryKind::Aliases),
            effort_levels: model
                .supported_reasoning_levels
                .as_ref()
                .map(|levels| levels.iter().map(|level| level.id.clone()).collect())
                .unwrap_or_default(),
            default_effort: model
                .default_reasoning_level
                .clone()
                .unwrap_or_else(|| "medium".to_string()),
            effort_source: ClaudeCodeModelSource::Fallback,
            effort_verified: false,
            description: model.description.clone(),
            reasoning_control: None,
        })
        .collect()
}

fn apply_available_model_allowlist(
    models: Vec<ClaudeCodeModel>,
    allowlist: Option<&[String]>,
) -> Vec<ClaudeCodeModel> {
    let Some(allowlist) = allowlist.filter(|list| !list.is_empty()) else {
        return models;
    };
    let allowed: HashSet<String> = allowlist.iter().map(|item| item.to_lowercase()).collect();
    let filtered: Vec<ClaudeCodeModel> = models
        .iter()
        .filter(|model| {
            [
                &model.value,
                &model.family,
                &model.canonical_id,
                &model.label,
            ]
            .iter()
            .any(|field| allowed.contains(&field.to_lowercase()))
        })
        .cloned()
        .collect();
    if filtered.is_empty() {
        models
    } else {
        filtered
    }
}

fn default_claude_settings_path(host: &Host) -> Option<String> {
    let home = host.env.get("USERPROFILE").or_else(|| host.env.get("HOME"));
    let config_dir = match host
        .env
        .get("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
    {
        Some(dir) => Some(dir.to_string()),
        None => home
            .filter(|home| !home.is_empty())
            .map(|home| host.join(&[home, ".claude"])),
    }?;
    Some(host.join(&[&config_dir, "settings.json"]))
}

fn read_claude_settings(path: Option<&str>) -> Option<ClaudeSettingsInfo> {
    let path = path.filter(|path| !path.is_empty())?;
    if !std::path::Path::new(path).exists() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let Ok(Value::Object(parsed)) = ubume_json::parse(&String::from_utf8_lossy(&bytes)) else {
        return None;
    };
    // Claude's settings have used both camelCase and snake_case names across versions.
    let available_models =
        read_string_array(coalesce(&parsed, &["availableModels", "available_models"]));
    let models = match coalesce(&parsed, &["modelOverrides", "model_overrides"]) {
        Some(Value::Object(overrides)) => overrides
            .iter()
            .filter_map(|(key, value)| {
                let raw = match value {
                    Value::Object(fields) => {
                        let mut merged = Object::new();
                        merged.insert("id".into(), Value::String(key.clone()));
                        for (field, inner) in fields {
                            merged.insert(field.clone(), inner.clone());
                        }
                        Value::Object(merged)
                    }
                    _ => Value::String(key.clone()),
                };
                normalize_claude_code_model(&raw, ClaudeCodeModelSource::Settings)
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(ClaudeSettingsInfo {
        path: path.to_string(),
        model: read_string(coalesce(
            &parsed,
            &["model", "defaultModel", "default_model"],
        )),
        effort_level: read_string(coalesce(&parsed, &["effortLevel", "effort_level"])),
        available_models,
        models: Some(models),
        env: parsed.get("env").and_then(Value::as_object).cloned(),
        model_settings: parsed
            .get("modelSettings")
            .and_then(Value::as_object)
            .cloned(),
        max_effort_level: read_string(parsed.get("maxEffortLevel")),
    })
}

/// The managed settings file Claude Code reads on `platform`.
pub fn managed_claude_settings_path(host: &Host) -> String {
    if host.platform.is_windows() {
        let program_files = host.env.get("ProgramFiles").unwrap_or("C:\\Program Files");
        host.join(&[program_files, "ClaudeCode", "managed-settings.json"])
    } else if host.platform.is_macos() {
        "/Library/Application Support/ClaudeCode/managed-settings.json".to_string()
    } else {
        "/etc/claude-code/managed-settings.json".to_string()
    }
}

fn merge_objects(previous: Option<&Object>, next: Option<&Object>) -> Object {
    let mut merged = previous.cloned().unwrap_or_default();
    for (key, value) in next.into_iter().flatten() {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

fn effort_rank(id: &str) -> Option<usize> {
    EFFORT_ORDER.iter().position(|level| *level == id)
}

fn read_effective_claude_settings(
    options: &DiscoverClaudeCodeOptions<'_>,
    host: &Host,
) -> Option<ClaudeSettingsInfo> {
    // An explicit path (including null) is also the isolation boundary for callers and tests.
    match &options.settings_path {
        Tri::Null => return None,
        Tri::Value(path) => return read_claude_settings(Some(path)),
        Tri::Absent => {}
    }
    let managed = options
        .managed_settings_path
        .clone()
        .unwrap_or_else(|| managed_claude_settings_path(host));
    let sources = [
        read_claude_settings(default_claude_settings_path(host).as_deref()),
        read_claude_settings(Some(&host.join(&[
            &options.cwd,
            ".claude",
            "settings.json",
        ]))),
        read_claude_settings(Some(&host.join(&[
            &options.cwd,
            ".claude",
            "settings.local.json",
        ]))),
        read_claude_settings(Some(&managed)),
    ];
    sources
        .into_iter()
        .flatten()
        .fold(None, |previous: Option<ClaudeSettingsInfo>, source| {
            let previous = previous.unwrap_or_default();
            let mut caps: Vec<String> = [&previous.max_effort_level, &source.max_effort_level]
                .into_iter()
                .flatten()
                .filter(|id| effort_rank(id).is_some())
                .cloned()
                .collect();
            caps.sort_by_key(|id| effort_rank(id));
            Some(ClaudeSettingsInfo {
                path: source.path.clone(),
                model: source.model.clone().or(previous.model.clone()),
                effort_level: source
                    .effort_level
                    .clone()
                    .or(previous.effort_level.clone()),
                available_models: source
                    .available_models
                    .clone()
                    .or(previous.available_models.clone()),
                models: match &source.models {
                    Some(models) if !models.is_empty() => Some(models.clone()),
                    _ => previous.models.clone(),
                },
                env: Some(merge_objects(previous.env.as_ref(), source.env.as_ref())),
                model_settings: Some(merge_objects(
                    previous.model_settings.as_ref(),
                    source.model_settings.as_ref(),
                )),
                max_effort_level: caps.into_iter().next(),
            })
        })
}

fn apply_claude_effort_capabilities(
    model: ClaudeCodeModel,
    cli_levels: Option<&[String]>,
    settings: Option<&ClaudeSettingsInfo>,
) -> ClaudeCodeModel {
    let known = get_known_claude_code_effort(&model.canonical_id);
    let explicit = model.effort_source != ClaudeCodeModelSource::Fallback;
    // Tool-wide choices only establish that the flag is accepted. Never use them alone as
    // a model's capabilities, including for unversioned fallback aliases.
    let mut levels: Vec<String> = if explicit {
        model.effort_levels.clone()
    } else {
        match (&known, cli_levels) {
            (Some(known), Some(cli)) => known
                .levels
                .iter()
                .filter(|id| cli.contains(id))
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    };
    if let Some(cap) = settings
        .and_then(|settings| settings.max_effort_level.as_deref())
        .and_then(effort_rank)
    {
        levels.retain(|id| effort_rank(id).is_some_and(|rank| rank <= cap));
    }
    if model
        .reasoning_control
        .as_ref()
        .is_some_and(|control| !matches!(control, ReasoningControl::Levels { .. }))
    {
        levels.clear();
    }
    let per_model = settings
        .and_then(|settings| settings.model_settings.as_ref())
        .and_then(|values| values.get(&model.canonical_id))
        .and_then(Value::as_object)
        .and_then(|per_model| read_string(per_model.get("effortLevel")));
    let preferred = per_model
        .or_else(|| settings.and_then(|settings| settings.effort_level.clone()))
        .or_else(|| {
            if explicit {
                Some(model.default_effort.clone())
            } else {
                known.as_ref().map(|known| known.default.clone())
            }
        })
        .unwrap_or_default();
    let known_default = known
        .as_ref()
        .map(|known| known.default.clone())
        .unwrap_or_default();
    let default_effort = if levels.contains(&preferred) {
        preferred
    } else if explicit && levels.contains(&model.default_effort) {
        model.default_effort.clone()
    } else if levels.contains(&known_default) {
        known_default
    } else {
        levels.first().cloned().unwrap_or_default()
    };
    let effort_source = if explicit {
        model.effort_source
    } else if levels.is_empty() {
        ClaudeCodeModelSource::Fallback
    } else {
        ClaudeCodeModelSource::ClaudeCodeCommand
    };
    let effort_verified = if explicit {
        model.effort_verified
    } else {
        known.is_some() && cli_levels.is_some()
    };
    let reasoning_control = model.reasoning_control.clone().or_else(|| {
        Some(if levels.is_empty() {
            if known.as_ref().is_some_and(|known| known.levels.is_empty()) || explicit {
                ReasoningControl::Unsupported
            } else {
                ReasoningControl::Unknown
            }
        } else {
            ReasoningControl::Levels {
                levels: get_claude_code_effort_levels(&levels),
                r#default: default_effort.clone(),
                transport: ReasoningTransport::Parameter,
            }
        })
    });
    ClaudeCodeModel {
        effort_levels: levels,
        default_effort,
        effort_source,
        effort_verified,
        reasoning_control,
        ..model
    }
}

fn run_claude_command(
    executable: &str,
    args: &[&str],
    cwd: &str,
    run: RunCommandFn<'_>,
    timeout_ms: f64,
    host: &Host,
) -> Result<CommandResult, String> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let spawn = build_claude_spawn_spec(executable, &args, host)?;
    run(CommandSpec {
        executable: spawn.executable,
        args: spawn.args,
        cwd: cwd.to_string(),
        timeout_ms: Some(timeout_ms),
        ..CommandSpec::default()
    })
}

fn succeeded(result: &CommandResult) -> bool {
    result.status == CommandStatus::Completed && result.exit_code == Some(0)
}

fn parse_models_from_json_output(stdout: &str) -> Vec<ClaudeCodeModel> {
    let Ok(parsed) = ubume_json::parse(js::trim(stdout)) else {
        return Vec::new();
    };
    let empty = Vec::new();
    let raw_models = match &parsed {
        Value::Array(items) => items,
        Value::Object(record) => match (record.get("models"), record.get("data")) {
            (Some(Value::Array(models)), _) => models,
            (_, Some(Value::Array(data))) => data,
            _ => &empty,
        },
        _ => &empty,
    };
    dedupe_models(
        raw_models
            .iter()
            .filter_map(|raw| {
                normalize_claude_code_model(raw, ClaudeCodeModelSource::ClaudeCodeCommand)
            })
            .collect(),
    )
}

/// Models found in the installed Claude Code package.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodePackageMetadataDiscovery {
    /// The file the model ids were read from.
    pub source_path: String,
    /// Every model id found, in order of first appearance.
    pub raw_model_ids: Vec<String>,
    /// The newest model of each family, as an alias.
    pub models: Vec<ClaudeCodeModel>,
}

fn unique_strings(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| !value.is_empty() && seen.insert(value.clone()))
        .collect()
}

fn executable_path_candidates(command: &str, host: &Host) -> Vec<String> {
    if command.contains(['/', '\\']) {
        return vec![command.to_string()];
    }
    let windows = host.platform.is_windows();
    let path_value = host.env.get("PATH").unwrap_or("");
    let extensions: Vec<&str> = if windows {
        host.env
            .get("PATHEXT")
            .unwrap_or(".EXE;.CMD;.BAT")
            .split(';')
            .filter(|extension| !extension.is_empty())
            .collect()
    } else {
        vec![""]
    };
    let mut candidates = Vec::new();
    for directory in path_value.split(if windows { ';' } else { ':' }) {
        if directory.is_empty() {
            continue;
        }
        for extension in &extensions {
            candidates.push(host.join(&[directory, &format!("{command}{extension}")]));
        }
    }
    candidates
}

/// What `fs.realpathSync.native` returns: the resolved path without Windows' extended-length
/// prefix.
fn native_realpath(path: &str, flavor: Flavor) -> Option<String> {
    let real = std::fs::canonicalize(path).ok()?;
    let text = real.to_string_lossy().into_owned();
    if flavor != Flavor::Win32 {
        return Some(text);
    }
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{rest}"));
    }
    Some(
        text.strip_prefix(r"\\?\")
            .map_or(text.clone(), str::to_string),
    )
}

fn default_claude_metadata_paths(resolved_command: &str, host: &Host) -> Vec<String> {
    let flavor = host.flavor();
    let mut candidates = Vec::new();
    for executable in executable_path_candidates(resolved_command, host) {
        candidates.push(executable.clone());
        // Best effort only: package metadata must never block probing the tool.
        if let Some(real) = native_realpath(&executable, flavor) {
            candidates.push(real.clone());
            let package = flavor.dirname(flavor.dirname(&real)).to_string();
            candidates.push(flavor.join(&[&package, "package.json"]));
        }
    }
    unique_strings(candidates)
}

fn extract_claude_model_ids_from_metadata(raw: &[u8]) -> Vec<String> {
    unique_strings(
        METADATA_ID
            .find_iter(raw)
            .map(|found| String::from_utf8_lossy(found.as_bytes()).into_owned()),
    )
}

fn alias_resolved_model(family: &str, canonical_id: &str, version: &str) -> ClaudeCodeModel {
    ClaudeCodeModel {
        label: normalize_claude_display_label(canonical_id, None),
        family: family.to_string(),
        value: family.to_string(),
        canonical_id: canonical_id.to_string(),
        source: ClaudeCodeModelSource::ClaudeCodePackage,
        version: Some(version.to_string()),
        is_fallback: false,
        discovery_kind: Some(ModelDiscoveryKind::Aliases),
        effort_levels: fallback_effort_ids(family),
        default_effort: fallback_default_effort(family),
        effort_source: ClaudeCodeModelSource::Fallback,
        effort_verified: false,
        description: Some(format!(
            "Claude Code alias resolved to {canonical_id} from installed package metadata"
        )),
        reasoning_control: None,
    }
}

fn resolve_alias_models_with_package_metadata(
    models: Vec<ClaudeCodeModel>,
    package: Option<&ClaudeCodePackageMetadataDiscovery>,
) -> Vec<ClaudeCodeModel> {
    let Some(package) = package else {
        return models;
    };
    let by_family: HashMap<&str, &ClaudeCodeModel> = package
        .models
        .iter()
        .map(|model| (model.family.as_str(), model))
        .collect();
    models
        .into_iter()
        .map(|model| {
            if !is_vague_claude_family_label(&model.value) || model.version.is_some() {
                return model;
            }
            let Some(resolved) = by_family.get(model.family.as_str()) else {
                return model;
            };
            if model.effort_source == ClaudeCodeModelSource::Fallback
                && model.reasoning_control.is_none()
            {
                (*resolved).clone()
            } else {
                ClaudeCodeModel {
                    canonical_id: resolved.canonical_id.clone(),
                    version: resolved.version.clone(),
                    label: resolved.label.clone(),
                    ..model
                }
            }
        })
        .collect()
}

/// Reads model ids from the installed Claude Code package without sending a prompt. With
/// `metadata_paths`, those files are read instead of the executable found on `PATH`.
pub fn discover_models_from_claude_package_metadata(
    resolved_command: &str,
    metadata_paths: Option<&[String]>,
    host: &Host,
) -> Option<ClaudeCodePackageMetadataDiscovery> {
    let paths = match metadata_paths {
        Some(paths) => unique_strings(paths.iter().cloned()),
        None => default_claude_metadata_paths(resolved_command, host),
    };
    for path in paths {
        if !std::path::Path::new(&path).exists() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let raw_model_ids = extract_claude_model_ids_from_metadata(&bytes);
        let mut latest: HashMap<&'static str, (String, String)> = HashMap::new();
        for id in &raw_model_ids {
            let family = model_family_from_value(id);
            let Some(version) = version_from_model_text(id) else {
                continue;
            };
            let newer = latest.get(family).is_none_or(|(_, existing)| {
                compare_version_strings(&version, existing) == std::cmp::Ordering::Greater
            });
            if newer {
                latest.insert(family, (id.clone(), version));
            }
        }
        let models: Vec<ClaudeCodeModel> = FAMILIES
            .iter()
            .filter_map(|family| {
                latest
                    .get(family)
                    .map(|(id, version)| alias_resolved_model(family, id, version))
            })
            .collect();
        if !models.is_empty() {
            return Some(ClaudeCodePackageMetadataDiscovery {
                source_path: path,
                raw_model_ids,
                models,
            });
        }
    }
    None
}

// Claude Code does not consistently advertise JSON model listing in its help text, so these
// well-known command shapes are probed directly first, before falling back to help-text
// analysis. Each probe fails fast (non-zero exit) when unsupported.
const PROBE_MODEL_LIST_ARGS: [[&str; 3]; 3] = [
    ["model", "list", "--json"],
    ["models", "--json", ""],
    ["models", "list", "--json"],
];

fn probe_args(probe: &[&'static str; 3]) -> Vec<&'static str> {
    probe
        .iter()
        .copied()
        .filter(|arg| !arg.is_empty())
        .collect()
}

fn candidate_model_list_args(help_output: &str) -> Vec<Vec<&'static str>> {
    let text = help_output.to_lowercase();
    let json = text.contains("--json");
    let mut candidates = Vec::new();
    if MODEL_LIST.is_match(&text) && json {
        candidates.push(vec!["model", "list", "--json"]);
    }
    if MODELS_LIST.is_match(&text) && json {
        candidates.push(vec!["models", "list", "--json"]);
    }
    if MODELS_WORD.is_match(&text) && json {
        candidates.push(vec!["models", "--json"]);
    }
    candidates
}

fn discover_models_from_claude_help(
    executable: &str,
    cwd: &str,
    run: RunCommandFn<'_>,
    timeout_ms: f64,
    root_help_text: &str,
    host: &Host,
) -> Result<Vec<ClaudeCodeModel>, String> {
    // Step 1: try well-known command shapes directly, without requiring the help text to
    // advertise them; Claude Code versions vary in whether and how they expose one.
    let mut tried: HashSet<Vec<&str>> = HashSet::new();
    for probe in &PROBE_MODEL_LIST_ARGS {
        let args = probe_args(probe);
        tried.insert(args.clone());
        let result = run_claude_command(executable, &args, cwd, run, timeout_ms, host)?;
        if succeeded(&result) {
            let models = parse_models_from_json_output(&result.stdout);
            if !models.is_empty() {
                return Ok(models);
            }
        }
    }
    // Step 2: help-text detection, for future versions that advertise other commands.
    let model_help =
        run_claude_command(executable, &["model", "--help"], cwd, run, timeout_ms, host)?;
    let mut candidates = candidate_model_list_args(root_help_text);
    if succeeded(&model_help) {
        candidates.extend(candidate_model_list_args(&format!(
            "{}\n{}",
            model_help.stdout, model_help.stderr
        )));
    }
    for args in candidates {
        if tried.contains(&args) {
            continue;
        }
        let result = run_claude_command(executable, &args, cwd, run, timeout_ms, host)?;
        if !succeeded(&result) {
            continue;
        }
        let models = parse_models_from_json_output(&result.stdout);
        if !models.is_empty() {
            return Ok(models);
        }
    }
    Ok(Vec::new())
}

/// Turns discovered Claude Code models into shared models, keeping where their reasoning
/// levels came from.
pub fn claude_code_models_to_provider_models(models: &[ClaudeCodeModel]) -> Vec<ProviderModel> {
    models
        .iter()
        .map(|model| {
            let description = model
                .description
                .clone()
                .unwrap_or_else(|| match model.source {
                    ClaudeCodeModelSource::Fallback => format!(
                        "{} - Fallback defaults{}",
                        model.label,
                        if model.effort_verified {
                            ""
                        } else {
                            "; effort metadata unverified"
                        }
                    ),
                    ClaudeCodeModelSource::Settings
                    | ClaudeCodeModelSource::Config
                    | ClaudeCodeModelSource::ClaudeCodeConfig => {
                        format!("{} - From Claude settings", model.label)
                    }
                    source => format!(
                        "{} - {} ({})",
                        model.label,
                        if model.discovery_kind == Some(ModelDiscoveryKind::Aliases) {
                            "Claude Code alias resolved"
                        } else {
                            "Discovered from Claude Code"
                        },
                        source.id()
                    ),
                });
            let levels = get_claude_code_effort_levels(&model.effort_levels);
            ProviderModel {
                mistral_execution_class: None,
                execution_verified: None,
                provider_id: None,
                deployment: None,
                verified_at: None,
                available: Tri::Absent,
                capabilities: None,
                context_window: Tri::Absent,
                reasoning_control: Some(model.reasoning_control.clone().unwrap_or_else(|| {
                    if model.effort_levels.is_empty() {
                        ReasoningControl::Unknown
                    } else {
                        ReasoningControl::Levels {
                            levels: levels.clone(),
                            r#default: model.default_effort.clone(),
                            transport: ReasoningTransport::Parameter,
                        }
                    }
                })),
                id: model.value.clone(),
                model_id: model.value.clone(),
                label: model.label.clone(),
                description: Some(description),
                default_reasoning_level: (!model.effort_levels.is_empty())
                    .then(|| model.default_effort.clone()),
                supported_reasoning_levels: Some(levels),
                source: Some(model.source.model_source()),
                canonical_id: Some(model.canonical_id.clone()),
                family: Some(model.family.clone()),
                version: model.version.clone(),
                is_fallback: Some(model.is_fallback),
                discovery_kind: model.discovery_kind,
                effort_source: Some(model.effort_source.effort_source()),
                effort_verified: Some(model.effort_verified),
                raw: Tri::Absent,
            }
        })
        .collect()
}

fn number(value: f64) -> DiagnosticValue {
    DiagnosticValue::Number(value)
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

fn text_or_null(value: Option<&str>) -> DiagnosticValue {
    value.map_or(DiagnosticValue::Null, text)
}

/// Combines bounded probes of the tool, its settings and its installed package, and falls
/// back to explicit fallback records when discovery is unavailable. An error only when the
/// executable cannot be resolved or a command cannot be started.
pub fn discover_claude_code_capabilities(
    options: &DiscoverClaudeCodeOptions<'_>,
    host: &Host,
    clock: &dyn Clock,
) -> Result<ClaudeCodeCapabilityDiscovery, String> {
    let real_runner = |spec: CommandSpec| default_run_command(spec, host);
    let run: RunCommandFn<'_> = match options.run_command {
        Some(run) => run,
        None => &real_runner,
    };
    let timeout_ms = options.timeout_ms.unwrap_or(10_000.0);
    let cwd = options.cwd.as_str();
    let resolved_command = resolve_claude_executable(
        CachedExecutableOptions {
            run_command: options.run_command,
            cwd: Some(cwd),
            configured_path: options.configured_path.as_deref(),
        },
        host,
        &RealFiles,
    )?;

    let auth_result = run_claude_command(
        &resolved_command,
        &["auth", "status"],
        cwd,
        run,
        timeout_ms,
        host,
    )?;
    let auth_json = if succeeded(&auth_result) {
        parse_claude_auth_status(&auth_result.stdout)
    } else {
        None
    };
    let auth = match &auth_json {
        Some(auth) if auth.logged_in => auth.clone(),
        _ => ClaudeCodeAuthInfo {
            logged_in: false,
            auth_method: None,
            api_provider: None,
            subscription_type: None,
        },
    };

    let settings = read_effective_claude_settings(options, host);
    let help_result =
        run_claude_command(&resolved_command, &["--help"], cwd, run, timeout_ms, host)?;
    let help_text = if succeeded(&help_result) {
        format!("{}\n{}", help_result.stdout, help_result.stderr)
    } else {
        String::new()
    };
    let cli_effort_levels = parse_claude_effort_levels_from_help(&help_text);
    let discovered = discover_models_from_claude_help(
        &resolved_command,
        cwd,
        run,
        timeout_ms,
        &help_text,
        host,
    )?;
    let package = discover_models_from_claude_package_metadata(
        &resolved_command,
        options.metadata_paths.as_deref(),
        host,
    );

    let mut model_source = ClaudeCodeModelSource::Fallback;
    let mut models = fallback_claude_models();
    if !discovered.is_empty() {
        let resolved = resolve_alias_models_with_package_metadata(discovered, package.as_ref());
        model_source = if !resolved.is_empty()
            && resolved.iter().all(|model| model.version.is_some())
            && resolved
                .iter()
                .any(|model| model.source == ClaudeCodeModelSource::ClaudeCodePackage)
        {
            ClaudeCodeModelSource::ClaudeCodePackage
        } else {
            ClaudeCodeModelSource::ClaudeCodeCommand
        };
        models = resolved;
    } else if let Some(package) = package
        .as_ref()
        .filter(|package| !package.models.is_empty())
    {
        model_source = ClaudeCodeModelSource::ClaudeCodePackage;
        models = package.models.clone();
    } else if let Some(settings_models) = settings
        .as_ref()
        .and_then(|settings| settings.models.clone())
        .filter(|models| !models.is_empty())
    {
        model_source = ClaudeCodeModelSource::Settings;
        models = settings_models;
    } else if let Some(available) = settings
        .as_ref()
        .and_then(|settings| settings.available_models.as_ref())
        .filter(|available| !available.is_empty())
    {
        model_source = ClaudeCodeModelSource::Settings;
        models = available
            .iter()
            .filter_map(|model| {
                normalize_claude_code_model(
                    &Value::String(model.clone()),
                    ClaudeCodeModelSource::Settings,
                )
            })
            .collect();
    }

    if let Some(settings_model) = settings
        .as_ref()
        .and_then(|settings| settings.model.as_ref())
        && !settings_model.starts_with('-')
        && !has_whitespace_or_control(settings_model)
        && !models.iter().any(|model| {
            &model.value == settings_model
                || &model.canonical_id == settings_model
                || &model.family == settings_model
        })
        && let Some(normalized) = normalize_claude_code_model(
            &Value::String(settings_model.clone()),
            ClaudeCodeModelSource::Settings,
        )
    {
        models.insert(0, normalized);
        if model_source == ClaudeCodeModelSource::Fallback {
            model_source = ClaudeCodeModelSource::Settings;
        }
    }

    let models = apply_available_model_allowlist(
        dedupe_models(models),
        settings
            .as_ref()
            .and_then(|settings| settings.available_models.as_deref()),
    );
    let settings_env = settings.as_ref().and_then(|settings| settings.env.as_ref());
    let models: Vec<ClaudeCodeModel> = models
        .into_iter()
        .map(|model| {
            let pin_key = format!("ANTHROPIC_DEFAULT_{}_MODEL", model.family.to_uppercase());
            let pinned =
                read_string(settings_env.and_then(|env| env.get(&pin_key))).or_else(|| {
                    host.env
                        .get(&pin_key)
                        .and_then(|value| read_string(Some(&Value::String(value.to_string()))))
                });
            let third_party = THIRD_PARTY.is_match(auth.api_provider.as_deref().unwrap_or(""))
                || [
                    "CLAUDE_CODE_USE_BEDROCK",
                    "CLAUDE_CODE_USE_VERTEX",
                    "CLAUDE_CODE_USE_FOUNDRY",
                ]
                .iter()
                .any(|key| {
                    host.env.get(key) == Some("1")
                        || settings_env.and_then(|env| env.get(*key))
                            == Some(&Value::String("1".into()))
                });
            let model = if is_vague_claude_family_label(&model.value)
                && (pinned.is_some() || third_party)
            {
                let canonical_id = pinned.unwrap_or_else(|| model.value.clone());
                ClaudeCodeModel {
                    version: version_from_model_text(&canonical_id),
                    label: normalize_claude_display_label(&canonical_id, None),
                    canonical_id,
                    ..model
                }
            } else {
                model
            };
            apply_claude_effort_capabilities(model, cli_effort_levels.as_deref(), settings.as_ref())
        })
        .collect();

    let mut diagnostics: Diagnostics = IndexMap::new();
    diagnostics.insert(
        "authExitCode".into(),
        auth_result
            .exit_code
            .map_or(DiagnosticValue::Null, |code| number(code as f64)),
    );
    diagnostics.insert("authStatus".into(), text(auth_result.status.id()));
    diagnostics.insert(
        "authJsonParsed".into(),
        DiagnosticValue::Bool(auth_json.is_some()),
    );
    diagnostics.insert("loggedIn".into(), DiagnosticValue::Bool(auth.logged_in));
    diagnostics.insert(
        "permissionPromptsSupported".into(),
        DiagnosticValue::Bool(mentions_option(&help_text, "--permission-prompts")),
    );
    // Unknown help (empty) leaves both unset so callers keep their defaults.
    if !help_text.is_empty() {
        diagnostics.insert(
            "hostApprovalsSupported".into(),
            DiagnosticValue::Bool(claude_help_supports_host_approvals(&help_text)),
        );
        diagnostics.insert(
            "permissionModes".into(),
            text_or_null(
                parse_claude_permission_modes_from_help(&help_text)
                    .map(|modes| modes.join(","))
                    .as_deref(),
            ),
        );
    }
    diagnostics.insert("modelSource".into(), text(model_source.id()));
    diagnostics.insert(
        "settingsPath".into(),
        text_or_null(settings.as_ref().map(|settings| settings.path.as_str())),
    );
    diagnostics.insert(
        "packageMetadataPath".into(),
        text_or_null(package.as_ref().map(|package| package.source_path.as_str())),
    );
    diagnostics.insert(
        "packageMetadataModelCount".into(),
        number(
            package
                .as_ref()
                .map_or(0, |package| package.raw_model_ids.len()) as f64,
        ),
    );
    diagnostics.insert(
        "rawPackageModelIds".into(),
        text_or_null(
            package
                .as_ref()
                .map(|package| {
                    package
                        .raw_model_ids
                        .iter()
                        .take(12)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .as_deref(),
        ),
    );

    Ok(ClaudeCodeCapabilityDiscovery {
        provider: "anthropic",
        backend: "claude-code-cli",
        resolved_command,
        auth,
        models,
        model_source,
        discovered_at: crate::time::to_iso_string(clock.now_ms()).unwrap_or_default(),
        settings: settings.map(|settings| ClaudeSettingsSummary {
            path: settings.path,
            model: settings.model,
            effort_level: settings.effort_level,
            available_models: settings.available_models,
        }),
        diagnostics: Some(diagnostics),
    })
}

/// The default reasoning level of a discovered Claude model or its alias; `medium` when the
/// model is unknown or names none.
pub fn get_claude_model_default_effort(model_id: &str, models: &[ProviderModel]) -> String {
    find_claude_model(model_id, models)
        .and_then(|model| model.default_reasoning_level.clone())
        .unwrap_or_else(|| "medium".to_string())
}

/// Whether `value` holds whitespace as JavaScript's `\s` counts it, or a control character
/// (`\u0000` to `\u001f`, `\u007f`). Such a value could split or hide a command-line argument.
pub(crate) fn has_whitespace_or_control(value: &str) -> bool {
    value
        .chars()
        .any(|c| js::is_whitespace(c) || c <= '\u{1f}' || c == '\u{7f}')
}

/// Whether discovery says `model_id` accepts `effort`. Models do not share controls: each is
/// checked against its own metadata.
pub fn model_supports_claude_effort(
    model_id: &str,
    effort: Option<&str>,
    models: &[ProviderModel],
) -> bool {
    let Some(effort) = effort.filter(|effort| !effort.is_empty()) else {
        return false;
    };
    let Some(model) = find_claude_model(model_id, models) else {
        return false;
    };
    if let Some(control) = &model.reasoning_control {
        return matches!(control, ReasoningControl::Levels { levels, .. } if levels.iter().any(|level| level.id == effort));
    }
    model
        .supported_reasoning_levels
        .as_ref()
        .is_some_and(|levels| levels.iter().any(|level| level.id == effort))
}

/// Finds a model by its exact native name first, then its versioned id; only a bare family
/// name matches by family, so a versioned model never borrows a family's levels.
pub fn find_claude_model<'a>(
    model_id: &str,
    models: &'a [ProviderModel],
) -> Option<&'a ProviderModel> {
    find_claude_model_index(model_id, models).map(|index| &models[index])
}

/// The position of the model [`find_claude_model`] finds.
pub fn find_claude_model_index(model_id: &str, models: &[ProviderModel]) -> Option<usize> {
    let normalized = model_id.to_lowercase();
    models
        .iter()
        .position(|item| {
            item.model_id.to_lowercase() == normalized || item.id.to_lowercase() == normalized
        })
        .or_else(|| {
            models.iter().position(|item| {
                item.canonical_id
                    .as_ref()
                    .is_some_and(|id| id.to_lowercase() == normalized)
            })
        })
        .or_else(|| {
            if is_vague_claude_family_label(&normalized) {
                models.iter().position(|item| {
                    item.family
                        .as_ref()
                        .is_some_and(|family| family.to_lowercase() == normalized)
                })
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_sections_stop_at_the_next_option() {
        let help = "  --effort <level>  Effort\n     (low, high)\n  --format (text, json)";
        assert_eq!(
            parse_claude_effort_levels_from_help(help),
            Some(vec!["low".to_string(), "high".to_string()])
        );
        assert_eq!(
            parse_claude_effort_levels_from_help("  --effort <l> Effort\n  --format (text)"),
            None
        );
        assert_eq!(
            parse_claude_effort_levels_from_help("--EFFORT (Low, medium)"),
            Some(vec!["medium".to_string()])
        );
    }

    #[test]
    fn labels_name_the_family_and_version() {
        assert_eq!(
            normalize_claude_display_label("claude-opus-4-8", None),
            "Claude Opus 4.8"
        );
        assert_eq!(
            normalize_claude_display_label("x", Some("sonnet 4.6")),
            "Claude Sonnet 4.6"
        );
        assert_eq!(
            normalize_claude_display_label("haiku", None),
            "Claude Haiku (version unknown)"
        );
        assert_eq!(
            replace_family_word("Claude OPUS 4", "Opus"),
            "Claude Opus 4"
        );
        assert_eq!(replace_family_word("xopus opus", "Opus"), "xopus Opus");
    }

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(
            compare_version_strings("4.10", "4.9"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_version_strings("5", "5.0"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(parse_int(" 12abc"), 12.0);
        assert!(parse_int("x").is_nan());
    }
}
