//! Shared provider model facts: Claude Code's effort levels, the Anthropic aliases offered
//! when discovery is unavailable, and the conversion to the Codex-style capability list
//! older consumers read.

use std::borrow::Cow;

use ubume_json::Tri;

use super::claude_code_discovery::find_claude_model;
use super::types::{
    ProviderId, ProviderModel, ProviderModelSource, ReasoningControl, ReasoningEffortSource,
    ReasoningTransport,
};
use crate::clock::Clock;
use crate::config::settings::format_reasoning_label;
use crate::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, ModelCapabilitySource, ModelCapabilityStatus,
    ReasoningEffortCapability,
};
use crate::models::reasoning_control::ReasoningTool;

const EFFORT_LEVELS: [(&str, &str, &str); 5] = [
    ("low", "Low", "Claude Code low effort."),
    ("medium", "Medium", "Claude Code medium effort."),
    ("high", "High", "Claude Code high effort."),
    ("xhigh", "XHigh", "Claude Code extra-high effort."),
    ("max", "Max", "Claude Code maximum effort."),
];

/// Claude Code's effort levels, lowest first.
pub fn claude_code_effort_levels() -> Vec<ReasoningEffortCapability> {
    EFFORT_LEVELS
        .iter()
        .map(|(id, label, description)| ReasoningEffortCapability {
            id: (*id).to_string(),
            label: (*label).to_string(),
            description: Some((*description).to_string()),
        })
        .collect()
}

/// The effort levels a Claude model documents and its default level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownClaudeCodeEffort {
    /// The level ids, lowest first; empty for a model without effort control.
    pub levels: Vec<String>,
    /// The default level id; empty when there are no levels.
    pub default: String,
}

const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// Finds `(?:^|[.:/])claude-(fable|opus|sonnet|haiku)-(\d+(?:-\d+)*)` followed by the end,
/// `[1m]`, `-v<digit>` or `:`/`@` and a digit, as the reference's expression does, trying
/// shorter version runs when a longer one is not followed by one of those.
fn claude_family_and_version(lower: &str) -> Option<(&'static str, &str)> {
    let bytes = lower.as_bytes();
    let mut search = 0;
    while let Some(found) = lower[search..].find("claude-") {
        let start = search + found;
        search = start + 1;
        if start > 0 && !matches!(bytes[start - 1], b'.' | b':' | b'/') {
            continue;
        }
        let after_prefix = start + "claude-".len();
        let Some(family) = FAMILIES
            .iter()
            .find(|family| lower[after_prefix..].starts_with(&format!("{family}-")))
        else {
            continue;
        };
        let version_start = after_prefix + family.len() + 1;
        // The longest run of digits joined by single dashes.
        let mut run_end = version_start;
        let mut index = version_start;
        loop {
            let digits = bytes[index..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits == 0 {
                break;
            }
            index += digits;
            run_end = index;
            if bytes.get(index) == Some(&b'-') {
                index += 1;
            } else {
                break;
            }
        }
        // Every end of the run after a digit, longest first, as backtracking tries them.
        for end in (version_start + 1..=run_end).rev() {
            if !bytes[end - 1].is_ascii_digit() {
                continue;
            }
            let rest = &bytes[end..];
            let followed = rest.is_empty()
                || rest.starts_with(b"[1m]")
                || (rest.len() >= 3
                    && rest[0] == b'-'
                    && rest[1] == b'v'
                    && rest[2].is_ascii_digit())
                || (rest.len() >= 2 && matches!(rest[0], b':' | b'@') && rest[1].is_ascii_digit());
            if followed {
                return Some((family, &lower[version_start..end]));
            }
        }
    }
    None
}

/// The effort levels Claude Code documents for a model (as of 2026-12): a constraint of the
/// model, not proof that the installed tool accepts the flag. Unknown versions return `None`
/// instead of inheriting the newest model's levels, so native metadata is required.
pub fn get_known_claude_code_effort(model_id: &str) -> Option<KnownClaudeCodeEffort> {
    let lower = model_id.to_lowercase();
    let (family, version) = claude_family_and_version(&lower)?;
    let mut parts: Vec<&str> = version.split('-').collect();
    if parts.len() > 1
        && parts
            .last()
            .is_some_and(|last| last.len() == 8 && last.bytes().all(|byte| byte.is_ascii_digit()))
    {
        parts.pop();
    }
    let version = parts.join(".");
    let all: Vec<String> = EFFORT_LEVELS
        .iter()
        .map(|(id, _, _)| (*id).to_string())
        .collect();
    let version = version.as_str();
    let current = match family {
        "fable" => matches!(version, "5" | "5.1" | "5.2"),
        "opus" => matches!(version, "4.7" | "4.8" | "5" | "5.5" | "5.6"),
        "sonnet" => matches!(version, "5" | "5.5" | "5.6"),
        _ => version == "5.5",
    };
    if current {
        let default = if matches!(version, "5.5" | "5.6") || (family, version) == ("fable", "5.2") {
            "medium"
        } else if family == "opus" && version == "4.7" {
            "xhigh"
        } else {
            "high"
        };
        return Some(KnownClaudeCodeEffort {
            levels: all,
            default: default.to_string(),
        });
    }
    if matches!(family, "opus" | "sonnet") && version == "4.6" {
        return Some(KnownClaudeCodeEffort {
            levels: all.into_iter().filter(|id| id != "xhigh").collect(),
            default: "high".to_string(),
        });
    }
    if matches!(version, "3" | "3.5" | "3.7" | "4" | "4.1" | "4.5") {
        return Some(KnownClaudeCodeEffort {
            levels: Vec::new(),
            default: String::new(),
        });
    }
    None
}

fn fallback_model(id: &str, family: &str) -> ProviderModel {
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: Some(ReasoningControl::Unknown),
        id: id.to_string(),
        model_id: id.to_string(),
        label: format!("Claude {family} (version unknown)"),
        description: Some(format!(
            "Claude {family} alias — version unknown because model discovery is unavailable"
        )),
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: Some(ProviderModelSource::Fallback),
        canonical_id: Some(id.to_string()),
        family: Some(id.to_string()),
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: Some(ReasoningEffortSource::Fallback),
        effort_verified: Some(false),
        raw: Tri::Absent,
    }
}

/// The Claude aliases offered when model discovery is unavailable. Their versions are not
/// known, so neither are their effort levels.
pub fn anthropic_fallback_models() -> Vec<ProviderModel> {
    vec![
        fallback_model("fable", "Fable"),
        fallback_model("opus", "Opus"),
        fallback_model("sonnet", "Sonnet"),
        fallback_model("haiku", "Haiku"),
    ]
}

fn is_runtime_source(source: Option<ProviderModelSource>) -> bool {
    matches!(
        source,
        Some(
            ProviderModelSource::Discovered
                | ProviderModelSource::ClaudeCode
                | ProviderModelSource::ClaudeCodeCommand
                | ProviderModelSource::ClaudeCodePackage
                | ProviderModelSource::ClaudeCodeCache
                | ProviderModelSource::ClaudeCodeConfig
                | ProviderModelSource::Settings
                | ProviderModelSource::Config
        )
    )
}

/// Whether these are the models of a Claude route: the API names its provider, Claude Code's
/// lists name a Claude family. No other provider does either.
fn are_claude_models(models: &[ProviderModel]) -> bool {
    models.iter().any(|model| {
        model.provider_id == Some(ProviderId::Anthropic)
            || (is_runtime_source(model.source)
                || model.source == Some(ProviderModelSource::Fallback))
                && model
                    .family
                    .as_deref()
                    .is_some_and(|family| FAMILIES.contains(&family))
    })
}

/// The entry of the list that is the Claude model `current`, under that name or another.
fn listed_claude_model<'a>(
    models: &'a [ProviderModel],
    current: &str,
) -> Option<&'a ProviderModel> {
    let lower = current.to_lowercase();
    let base = lower.strip_suffix("[1m]").unwrap_or(&lower);
    find_claude_model(current, models).or_else(|| find_claude_model(base, models))
}

/// An entry for `current` from the table of what Claude Code offers, when it knows the model.
fn table_claude_model(current: &str) -> Option<ProviderModel> {
    let lower = current.to_lowercase();
    let (family, version) = claude_family_and_version(&lower)?;
    let known = get_known_claude_code_effort(current)?;
    let version: Vec<&str> = version.split('-').filter(|part| part.len() < 8).collect();
    let family_label = family[..1].to_uppercase() + &family[1..];
    let mut entry = unnamed_claude_model(current);
    entry.label = format!("Claude {family_label} {}", version.join("."));
    let levels = get_claude_code_effort_levels(&known.levels);
    entry.reasoning_control = Some(if levels.is_empty() {
        ReasoningControl::Unsupported
    } else {
        entry.default_reasoning_level = Some(known.default.clone());
        entry.supported_reasoning_levels = Some(levels.clone());
        ReasoningControl::Levels {
            levels,
            r#default: known.default,
            transport: ReasoningTransport::Parameter,
        }
    });
    Some(entry)
}

/// An entry that says nothing about `current` but its name.
fn unnamed_claude_model(current: &str) -> ProviderModel {
    ProviderModel {
        label: current.to_string(),
        description: None,
        canonical_id: None,
        family: None,
        ..fallback_model(current, "")
    }
}

/// How the Claude model in use is known, for what is shown of it and for what a run of it is
/// sent: the list's own entry, else, for Claude Code, the table. About a model its list does
/// not have, the Claude API is told nothing.
pub fn known_claude_model<'a>(
    models: &'a [ProviderModel],
    current: &str,
    tool: ReasoningTool,
) -> Option<Cow<'a, ProviderModel>> {
    match listed_claude_model(models, current) {
        Some(listed) => Some(Cow::Borrowed(listed)),
        None if tool == ReasoningTool::ClaudeCode => table_claude_model(current).map(Cow::Owned),
        None => None,
    }
}

/// An entry for a Claude model in use that the list does not name, and whether to hide it
/// because the list shows the same model under another name. `None` when nothing is missing.
/// A saved choice outlives the lists it came from, and must stay described.
fn claude_model_in_use(
    models: &[ProviderModel],
    current: &str,
    tool: ReasoningTool,
) -> Option<(ProviderModel, bool)> {
    let claude = matches!(
        tool,
        ReasoningTool::ClaudeCode | ReasoningTool::AnthropicApi
    );
    if current.is_empty()
        || !claude
        || !(models.is_empty() || are_claude_models(models))
        || models
            .iter()
            .any(|model| model.id == current || model.model_id == current)
    {
        return None;
    }
    let lower = current.to_lowercase();
    let base = lower.strip_suffix("[1m]").unwrap_or(&lower);
    let alias = base == "default" || FAMILIES.contains(&base);
    if let Some(found) = listed_claude_model(models, current) {
        let mut entry = found.clone();
        entry.id = current.to_string();
        entry.model_id = current.to_string();
        return Some((entry, alias));
    }
    let mut entry = table_claude_model(current).unwrap_or_else(|| unnamed_claude_model(current));
    if tool == ReasoningTool::AnthropicApi {
        // The table is Claude Code's: its name for the model holds, its levels do not.
        entry.reasoning_control = Some(ReasoningControl::Unknown);
        entry.default_reasoning_level = None;
        entry.supported_reasoning_levels = None;
    }
    Some((entry, false))
}

/// Presents provider models in the Codex capability shape older consumers read, without
/// claiming that Codex discovered them. The model named `current_model`, or the first one
/// when none is named, is the default. Nothing is added to the list.
///
/// Use this for the list of a provider other than the one in use, where `current_model`
/// belongs elsewhere. For the list of the provider whose model is in use, use
/// [`route_models_to_codex_capabilities`].
pub fn provider_models_to_codex_capabilities(
    models: &[ProviderModel],
    current_model: &str,
    clock: &dyn Clock,
) -> CodexModelCapabilities {
    capabilities_of(models, None, current_model, clock)
}

/// [`provider_models_to_codex_capabilities`] for the provider whose model `model_in_use`
/// is: a Claude model that the list does not name is added, so that it stays described.
/// `tool` is what the model's prompts go to.
/// Never pass another provider's model here: it would be listed as one of Claude's.
pub fn route_models_to_codex_capabilities(
    models: &[ProviderModel],
    model_in_use: &str,
    tool: ReasoningTool,
    clock: &dyn Clock,
) -> CodexModelCapabilities {
    let added = claude_model_in_use(models, model_in_use, tool);
    capabilities_of(models, added, model_in_use, clock)
}

fn capabilities_of(
    models: &[ProviderModel],
    added: Option<(ProviderModel, bool)>,
    current_model: &str,
    clock: &dyn Clock,
) -> CodexModelCapabilities {
    let capabilities = models
        .iter()
        .map(|model| (model, false))
        .chain(added.iter().map(|(model, hidden)| (model, *hidden)))
        .enumerate()
        .map(|(index, (model, hidden))| CodexModelCapability {
            id: model.id.clone(),
            model: model.model_id.clone(),
            label: model.label.clone(),
            description: model.description.clone(),
            available: model.available != Tri::Value(false),
            hidden,
            is_default: model.model_id == current_model || (current_model.is_empty() && index == 0),
            default_reasoning_level: model.default_reasoning_level.clone(),
            supported_reasoning_levels: model.supported_reasoning_levels.clone(),
            reasoning_level_count: model
                .supported_reasoning_levels
                .as_ref()
                .map(|levels| levels.len() as u64),
            reasoning_control: model.reasoning_control.clone(),
            reasoning_preference: None,
            source: if is_runtime_source(model.source) {
                ModelCapabilitySource::Runtime
            } else {
                ModelCapabilitySource::Fallback
            },
            raw: ubume_json::to_value(model).unwrap_or(ubume_json::Value::Null),
        })
        .collect();
    let any_discovered = models.iter().any(|model| is_runtime_source(model.source));
    CodexModelCapabilities {
        status: ModelCapabilityStatus::Ready,
        source: if any_discovered {
            ModelCapabilitySource::Runtime
        } else {
            ModelCapabilitySource::Fallback
        },
        models: capabilities,
        discovered_at: clock.now_ms(),
        executable: None,
        error: None,
    }
}

/// Effort levels for the given ids: Claude Code's own labels where the id is one of its
/// levels, otherwise the id with a formatted label and no description.
pub fn get_claude_code_effort_levels(ids: &[String]) -> Vec<ReasoningEffortCapability> {
    let known = claude_code_effort_levels();
    ids.iter()
        .map(|id| {
            known
                .iter()
                .find(|level| &level.id == id)
                .cloned()
                .unwrap_or_else(|| ReasoningEffortCapability {
                    id: id.clone(),
                    label: format_reasoning_label(id),
                    description: None,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_follows_the_documented_versions() {
        let effort = |id: &str| get_known_claude_code_effort(id).map(|known| known.default);
        assert_eq!(effort("claude-opus-4-7").as_deref(), Some("xhigh"));
        assert_eq!(
            effort("anthropic/claude-haiku-5-5[1m]").as_deref(),
            Some("medium")
        );
        assert_eq!(
            effort("claude-sonnet-4-6-20260101").as_deref(),
            Some("high")
        );
        assert_eq!(effort("claude-opus-4-5x"), None);
        assert_eq!(effort("xclaude-opus-4-7"), None);
        assert_eq!(
            get_known_claude_code_effort("claude-3-7-sonnet"),
            None,
            "the family comes first in the pattern"
        );
        assert_eq!(effort("claude-sonnet-3-7").as_deref(), Some(""));
        assert_eq!(effort("bedrock:claude-opus-5-v1").as_deref(), Some("high"));
    }
}
